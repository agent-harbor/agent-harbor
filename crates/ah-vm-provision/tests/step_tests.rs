// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests for individual provisioning steps.
//!
//! These tests verify:
//! - OS detection logic for Linux/macOS/Windows
//! - Idempotency checks (already-installed returns Ok without executing)
//! - Step ordering validation
//! - M5C: Follower install and fleet enrollment steps

use ah_remote_exec::{MockRemoteExecutor, ScriptedResponse};
use ah_vm_provision::steps::{
    BuildPrerequisitesStep, DetectedOs, FleetEnrollStep, FollowerInstallStep, NixInstallStep,
    OsDetectionStep, SshKeySetupStep, WorkspaceSetupStep,
};
use ah_vm_provision::{EnrollmentRecord, OperatingSystem, ProvisionStep, StepStatus};
use tempfile::TempDir;

// ===========================================================================
// OS Detection Tests
// ===========================================================================

/// Verify OS detection correctly identifies Linux from uname output.
#[tokio::test]
async fn test_os_detection_linux() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response("uname -s", ScriptedResponse::success("Linux\n"));
    mock.script_response("uname -r", ScriptedResponse::success("5.15.0-generic\n"));

    let step = OsDetectionStep::new();
    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Completed);
    assert!(result.message.contains("Linux"));

    let detected = step.detected_os().await.unwrap();
    assert_eq!(detected.os, OperatingSystem::Linux);
    assert!(detected.is_unix());
    assert!(!detected.is_windows());
}

/// Verify OS detection correctly identifies macOS from uname output.
#[tokio::test]
async fn test_os_detection_macos() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response("uname -s", ScriptedResponse::success("Darwin\n"));
    mock.script_response("uname -r", ScriptedResponse::success("23.0.0\n"));

    let step = OsDetectionStep::new();
    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Completed);
    assert!(result.message.contains("macOS"));

    let detected = step.detected_os().await.unwrap();
    assert_eq!(detected.os, OperatingSystem::Macos);
    assert!(detected.is_unix());
}

/// Verify OS detection correctly identifies Windows via PowerShell.
#[tokio::test]
async fn test_os_detection_windows() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");

    // uname fails on Windows.
    mock.script_response(
        "uname -s",
        ScriptedResponse::failure(1, "command not found"),
    );

    // PowerShell succeeds.
    mock.script_response(
        "powershell -Command \"Write-Output Windows\"",
        ScriptedResponse::success("Windows\n"),
    );
    mock.script_response(
        "powershell -Command \"(Get-WmiObject -Class Win32_OperatingSystem).Version\"",
        ScriptedResponse::success("10.0.19045\n"),
    );

    let step = OsDetectionStep::new();
    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Completed);
    assert!(result.message.contains("Windows"));

    let detected = step.detected_os().await.unwrap();
    assert_eq!(detected.os, OperatingSystem::Windows);
    assert!(detected.is_windows());
    assert!(!detected.is_unix());
}

/// Verify OS detection fails gracefully when neither uname nor PowerShell work.
#[tokio::test]
async fn test_os_detection_failure() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        "uname -s",
        ScriptedResponse::failure(1, "command not found"),
    );
    mock.script_response(
        "powershell -Command \"Write-Output Windows\"",
        ScriptedResponse::failure(1, "command not found"),
    );

    let step = OsDetectionStep::new();
    let result = step.execute(&mock).await;

    assert!(result.is_err());
}

/// Verify OS detection always runs (is_satisfied always returns false).
#[tokio::test]
async fn test_os_detection_always_runs() {
    let mock = MockRemoteExecutor::new("test-host", "testuser");
    let step = OsDetectionStep::new();

    // OS detection should never be "satisfied" - it always runs.
    let satisfied = step.is_satisfied(&mock).await.unwrap();
    assert!(!satisfied);
}

// ===========================================================================
// Nix Install Idempotency Tests
// ===========================================================================

/// Verify Nix install is skipped when Nix is already installed.
#[tokio::test]
async fn test_nix_install_skipped_when_present() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true; nix --version",
        ScriptedResponse::success("nix (Nix) 2.18.1\n"),
    );

    let step = NixInstallStep::with_os(OperatingSystem::Linux);
    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Skipped);
    assert!(result.message.contains("already installed"));

    // Verify that is_satisfied returns true.
    let satisfied = step.is_satisfied(&mock).await.unwrap();
    assert!(satisfied);
}

/// Verify is_satisfied returns false when Nix is not installed.
#[tokio::test]
async fn test_nix_install_not_satisfied_when_absent() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true; nix --version",
        ScriptedResponse::failure(127, "command not found"),
    );

    let step = NixInstallStep::with_os(OperatingSystem::Linux);
    let satisfied = step.is_satisfied(&mock).await.unwrap();
    assert!(!satisfied);
}

/// Verify Nix install returns Unsupported on Windows.
#[tokio::test]
async fn test_nix_install_unsupported_on_windows() {
    let mock = MockRemoteExecutor::new("test-host", "testuser");

    let step = NixInstallStep::with_os(OperatingSystem::Windows);
    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Unsupported);
    assert!(result.message.contains("not supported on Windows"));
}

// ===========================================================================
// Build Prerequisites Idempotency Tests
// ===========================================================================

/// Verify build prerequisites are skipped when all tools are present.
#[tokio::test]
async fn test_build_prereqs_skipped_when_all_present() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        "git --version",
        ScriptedResponse::success("git version 2.40.0\n"),
    );
    mock.script_response("curl --version", ScriptedResponse::success("curl 8.0.0\n"));
    mock.script_response(
        "rsync --version",
        ScriptedResponse::success("rsync version 3.2.7\n"),
    );

    let step = BuildPrerequisitesStep::with_os(OperatingSystem::Linux);
    step.set_nix_available(true).await;

    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Skipped);
    assert!(result.message.contains("already installed"));

    // Verify is_satisfied returns true.
    let satisfied = step.is_satisfied(&mock).await.unwrap();
    assert!(satisfied);
}

/// Verify is_satisfied returns false when some tools are missing.
#[tokio::test]
async fn test_build_prereqs_not_satisfied_when_missing() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        "git --version",
        ScriptedResponse::failure(127, "command not found"),
    );
    mock.script_response("curl --version", ScriptedResponse::success("curl 8.0.0\n"));
    mock.script_response(
        "rsync --version",
        ScriptedResponse::success("rsync version 3.2.7\n"),
    );

    let step = BuildPrerequisitesStep::new();
    let satisfied = step.is_satisfied(&mock).await.unwrap();
    assert!(!satisfied);
}

// ===========================================================================
// SSH Key Setup Idempotency Tests
// ===========================================================================

const TEST_PUBLIC_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI... test@example.com";
const TEST_KEY_ID: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI...";

/// Verify SSH key setup is skipped when key is already present.
#[tokio::test]
async fn test_ssh_key_setup_skipped_when_present() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        &format!(
            "grep -F '{}' ~/.ssh/authorized_keys 2>/dev/null || true",
            TEST_KEY_ID
        ),
        ScriptedResponse::success(&format!("{}\n", TEST_PUBLIC_KEY)),
    );

    let step = SshKeySetupStep::with_os(TEST_PUBLIC_KEY, OperatingSystem::Linux);
    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Skipped);
    assert!(result.message.contains("already"));

    // Verify is_satisfied returns true.
    let satisfied = step.is_satisfied(&mock).await.unwrap();
    assert!(satisfied);
}

/// Verify is_satisfied returns false when key is not present.
#[tokio::test]
async fn test_ssh_key_setup_not_satisfied_when_absent() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        &format!(
            "grep -F '{}' ~/.ssh/authorized_keys 2>/dev/null || true",
            TEST_KEY_ID
        ),
        ScriptedResponse::success(""),
    );

    let step = SshKeySetupStep::with_os(TEST_PUBLIC_KEY, OperatingSystem::Linux);
    let satisfied = step.is_satisfied(&mock).await.unwrap();
    assert!(!satisfied);
}

/// Verify SSH key setup fails with invalid key format.
#[tokio::test]
async fn test_ssh_key_setup_invalid_key_format() {
    let mock = MockRemoteExecutor::new("test-host", "testuser");

    let step = SshKeySetupStep::with_os("invalid-key", OperatingSystem::Linux);
    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Failed);
    assert!(result.message.contains("Invalid"));
}

// ===========================================================================
// Workspace Setup Idempotency Tests
// ===========================================================================

/// Verify workspace setup is skipped when directory exists.
#[tokio::test]
async fn test_workspace_setup_skipped_when_exists() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        "test -d ~/workspace && echo 'exists' || true",
        ScriptedResponse::success("exists\n"),
    );

    let step = WorkspaceSetupStep::with_os(OperatingSystem::Linux);
    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Skipped);
    assert!(result.message.contains("already exists"));

    // Verify is_satisfied returns true.
    let satisfied = step.is_satisfied(&mock).await.unwrap();
    assert!(satisfied);
}

/// Verify is_satisfied returns false when directory doesn't exist.
#[tokio::test]
async fn test_workspace_setup_not_satisfied_when_missing() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        "test -d ~/workspace && echo 'exists' || true",
        ScriptedResponse::success(""),
    );

    let step = WorkspaceSetupStep::with_os(OperatingSystem::Linux);
    let satisfied = step.is_satisfied(&mock).await.unwrap();
    assert!(!satisfied);
}

/// Verify workspace path differs by OS.
#[test]
fn test_workspace_path_by_os() {
    let step = WorkspaceSetupStep::new();

    assert_eq!(step.workspace_path(OperatingSystem::Linux), "~/workspace");
    assert_eq!(step.workspace_path(OperatingSystem::Macos), "~/workspace");
    assert_eq!(
        step.workspace_path(OperatingSystem::Windows),
        "C:\\workspace"
    );
}

// ===========================================================================
// Step Ordering Validation Tests
// ===========================================================================

/// Verify step names are consistent and as expected.
#[test]
fn test_step_names() {
    let os_detect = OsDetectionStep::new();
    assert_eq!(os_detect.name(), "OsDetection");

    let nix_install = NixInstallStep::new();
    assert_eq!(nix_install.name(), "NixInstall");

    let build_prereqs = BuildPrerequisitesStep::new();
    assert_eq!(build_prereqs.name(), "BuildPrerequisites");

    let ssh_key = SshKeySetupStep::new(TEST_PUBLIC_KEY);
    assert_eq!(ssh_key.name(), "SshKeySetup");

    let workspace = WorkspaceSetupStep::new();
    assert_eq!(workspace.name(), "WorkspaceSetup");
}

/// Verify step descriptions are non-empty.
#[test]
fn test_step_descriptions() {
    let os_detect = OsDetectionStep::new();
    assert!(!os_detect.description().is_empty());

    let nix_install = NixInstallStep::new();
    assert!(!nix_install.description().is_empty());

    let build_prereqs = BuildPrerequisitesStep::new();
    assert!(!build_prereqs.description().is_empty());

    let ssh_key = SshKeySetupStep::new(TEST_PUBLIC_KEY);
    assert!(!ssh_key.description().is_empty());

    let workspace = WorkspaceSetupStep::new();
    assert!(!workspace.description().is_empty());
}

// ===========================================================================
// DetectedOs Tests
// ===========================================================================

#[test]
fn test_detected_os_helpers() {
    let linux = DetectedOs::new(OperatingSystem::Linux, "Linux");
    assert!(linux.is_unix());
    assert!(!linux.is_windows());

    let macos = DetectedOs::new(OperatingSystem::Macos, "Darwin");
    assert!(macos.is_unix());
    assert!(!macos.is_windows());

    let windows = DetectedOs::new(OperatingSystem::Windows, "Windows");
    assert!(!windows.is_unix());
    assert!(windows.is_windows());
}

#[test]
fn test_detected_os_with_kernel_version() {
    let detected =
        DetectedOs::new(OperatingSystem::Linux, "Linux").with_kernel_version("5.15.0-generic");

    assert_eq!(detected.kernel_version, Some("5.15.0-generic".to_string()));
}

// ===========================================================================
// M5C: Follower Install Tests
// ===========================================================================

const NIX_SOURCE: &str =
    ". /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true";

/// Verify follower install is skipped when already installed.
#[tokio::test]
async fn test_follower_install_skipped_when_present() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        &format!("{}; ah-followerd --version", NIX_SOURCE),
        ScriptedResponse::success("ah-followerd 1.0.0\n"),
    );

    let step = FollowerInstallStep::new();
    step.set_os(OperatingSystem::Linux).await;
    step.set_nix_available(true).await;

    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Skipped);
    assert!(result.message.contains("already installed"));
}

/// Verify follower install with expected version skips when version matches.
#[tokio::test]
async fn test_follower_install_version_match_skipped() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        &format!("{}; ah-followerd --version", NIX_SOURCE),
        ScriptedResponse::success("ah-followerd 1.0.0\n"),
    );

    let step = FollowerInstallStep::new().with_expected_version("1.0.0");
    step.set_os(OperatingSystem::Linux).await;
    step.set_nix_available(true).await;

    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Skipped);
}

/// Verify follower install with expected version doesn't skip when version mismatches.
#[tokio::test]
async fn test_follower_install_version_mismatch_not_skipped() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        &format!("{}; ah-followerd --version", NIX_SOURCE),
        ScriptedResponse::success("ah-followerd 0.9.0\n"),
    );

    let step = FollowerInstallStep::new().with_expected_version("1.0.0");
    step.set_os(OperatingSystem::Linux).await;

    let is_satisfied = step.is_satisfied(&mock).await.unwrap();
    assert!(!is_satisfied);
}

/// Verify Nix mode is unsupported on Windows.
#[tokio::test]
async fn test_follower_install_nix_unsupported_on_windows() {
    let mock = MockRemoteExecutor::new("test-host", "testuser");

    let step = FollowerInstallStep::new();
    step.set_os(OperatingSystem::Windows).await;

    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Unsupported);
    assert!(result.message.contains("not supported on Windows"));
}

/// Verify follower install fails when Nix not available.
#[tokio::test]
async fn test_follower_install_fails_without_nix() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        &format!("{}; ah-followerd --version", NIX_SOURCE),
        ScriptedResponse::failure(127, "command not found"),
    );

    let step = FollowerInstallStep::new();
    step.set_os(OperatingSystem::Linux).await;
    step.set_nix_available(false).await;

    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Failed);
    assert!(result.message.contains("Nix is not available"));
}

/// Verify binary copy mode version check uses custom path.
#[tokio::test]
async fn test_follower_install_binary_copy_version_check() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        "/opt/ah-followerd --version",
        ScriptedResponse::success("ah-followerd 1.0.0\n"),
    );

    let step =
        FollowerInstallStep::with_binary_copy("/local/path/ah-followerd", "/opt/ah-followerd");
    step.set_os(OperatingSystem::Linux).await;

    let is_satisfied = step.is_satisfied(&mock).await.unwrap();
    assert!(is_satisfied);
}

/// Verify step name and description are set.
#[test]
fn test_follower_install_step_metadata() {
    let step = FollowerInstallStep::new();
    assert_eq!(step.name(), "FollowerInstall");
    assert!(!step.description().is_empty());
}

// ===========================================================================
// M5C: Fleet Enrollment Tests
// ===========================================================================

/// Verify fleet enrollment is skipped when record already exists locally.
#[tokio::test]
async fn test_fleet_enroll_skipped_when_record_exists() {
    let temp_dir = TempDir::new().unwrap();

    // Create existing record.
    let record = EnrollmentRecord::new(
        "test-host",
        "dev-fleet",
        OperatingSystem::Linux,
        vec!["tag1".to_string()],
    );
    record.save(temp_dir.path()).unwrap();

    let mock = MockRemoteExecutor::new("test-host", "testuser");

    let step = FleetEnrollStep::new("dev-fleet", "test-host", vec!["tag1".to_string()])
        .with_enrollment_dir(temp_dir.path());
    step.set_os(OperatingSystem::Linux).await;

    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Skipped);
    assert!(result.message.contains("already enrolled"));
}

/// Verify fleet enrollment is skipped when enrolled remotely.
#[tokio::test]
async fn test_fleet_enroll_skipped_when_enrolled_remotely() {
    let temp_dir = TempDir::new().unwrap();
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");

    mock.script_response(
        &format!(
            "{}; ah-followerd status --fleet 'dev-fleet' --name 'test-host'",
            NIX_SOURCE
        ),
        ScriptedResponse::success("enrolled\n"),
    );

    let step =
        FleetEnrollStep::new("dev-fleet", "test-host", vec![]).with_enrollment_dir(temp_dir.path());
    step.set_os(OperatingSystem::Linux).await;

    let result = step.execute(&mock).await.unwrap();

    // Should be skipped and a local record should be created.
    assert_eq!(result.status, StepStatus::Skipped);

    // Verify record was saved locally.
    let record_path = temp_dir.path().join("test-host.json");
    assert!(record_path.exists());
}

/// Verify fleet enrollment executes when not enrolled.
#[tokio::test]
async fn test_fleet_enroll_executes_when_not_enrolled() {
    let temp_dir = TempDir::new().unwrap();
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");

    // Status check - not enrolled.
    mock.script_response(
        &format!(
            "{}; ah-followerd status --fleet 'dev-fleet' --name 'test-host'",
            NIX_SOURCE
        ),
        ScriptedResponse::failure(1, "not enrolled"),
    );

    // Enrollment command succeeds.
    mock.script_response(
        &format!(
            "{}; ah-followerd enroll --fleet 'dev-fleet' --name 'test-host' --os linux",
            NIX_SOURCE
        ),
        ScriptedResponse::success(""),
    );

    let step =
        FleetEnrollStep::new("dev-fleet", "test-host", vec![]).with_enrollment_dir(temp_dir.path());
    step.set_os(OperatingSystem::Linux).await;

    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Completed);

    // Verify record was saved.
    let record_path = temp_dir.path().join("test-host.json");
    assert!(record_path.exists());

    // Verify we can retrieve the enrollment record.
    let retrieved = step.enrollment_record().await.unwrap();
    assert_eq!(retrieved.host_name, "test-host");
    assert_eq!(retrieved.fleet_name, "dev-fleet");
}

/// Verify fleet enrollment with tags.
#[tokio::test]
async fn test_fleet_enroll_with_tags() {
    let temp_dir = TempDir::new().unwrap();
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");

    // Status check - not enrolled.
    mock.script_response(
        &format!(
            "{}; ah-followerd status --fleet 'dev-fleet' --name 'test-host'",
            NIX_SOURCE
        ),
        ScriptedResponse::failure(1, "not enrolled"),
    );

    // Enrollment with tags.
    mock.script_response(
        &format!(
            "{}; ah-followerd enroll --fleet 'dev-fleet' --name 'test-host' --os linux --tag 'arch=x86_64' --tag 'env=dev'",
            NIX_SOURCE
        ),
        ScriptedResponse::success(""),
    );

    let step = FleetEnrollStep::new(
        "dev-fleet",
        "test-host",
        vec!["arch=x86_64".to_string(), "env=dev".to_string()],
    )
    .with_enrollment_dir(temp_dir.path());
    step.set_os(OperatingSystem::Linux).await;

    let result = step.execute(&mock).await.unwrap();

    assert_eq!(result.status, StepStatus::Completed);

    // Verify tags in saved record.
    let retrieved = step.enrollment_record().await.unwrap();
    assert_eq!(retrieved.tags.len(), 2);
}

/// Verify enrollment record can be loaded and has correct fields.
#[test]
fn test_enrollment_record_persistence() {
    let temp_dir = TempDir::new().unwrap();

    let record = EnrollmentRecord::new(
        "test-host",
        "dev-fleet",
        OperatingSystem::Linux,
        vec!["tag1".to_string(), "tag2".to_string()],
    )
    .with_remote_host("192.168.1.100");

    let path = record.save(temp_dir.path()).unwrap();

    let loaded = EnrollmentRecord::load(&path).unwrap();

    assert_eq!(loaded.host_name, "test-host");
    assert_eq!(loaded.fleet_name, "dev-fleet");
    assert_eq!(loaded.os, OperatingSystem::Linux);
    assert_eq!(loaded.tags.len(), 2);
    assert_eq!(loaded.remote_host, Some("192.168.1.100".to_string()));
}

/// Verify step name and description are set.
#[test]
fn test_fleet_enroll_step_metadata() {
    let step = FleetEnrollStep::new("fleet", "host", vec![]);
    assert_eq!(step.name(), "FleetEnroll");
    assert!(!step.description().is_empty());
}
