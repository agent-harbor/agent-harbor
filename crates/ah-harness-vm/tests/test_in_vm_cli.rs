// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression coverage for the `ah-harness-vm-test test-in-vm` operator
//! surface. These tests keep mock mode explicit so a passing mock JUnit
//! file cannot be mistaken for full AH suite verification.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

fn harness_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah-harness-vm-test"))
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("workspace root canonicalises")
}

fn run_harness<I, S>(args: I) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Command::new(harness_bin())
        .args(args)
        .env_remove("AH_TEST_IN_VM_ALLOW_MOCK")
        .env_remove("AH_TEST_IN_VM_RUNTIME_ROOT")
        .output()
        .expect("run ah-harness-vm-test")
}

fn run_harness_with_mock_env<I, S>(args: I) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Command::new(harness_bin())
        .args(args)
        .env("AH_TEST_IN_VM_ALLOW_MOCK", "1")
        .env_remove("AH_TEST_IN_VM_RUNTIME_ROOT")
        .output()
        .expect("run ah-harness-vm-test")
}

fn run_harness_with_env<I, S>(args: I, envs: &[(&str, &str)]) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = Command::new(harness_bin());
    command
        .args(args)
        .env_remove("AH_TEST_IN_VM_ALLOW_MOCK")
        .env_remove("AH_TEST_IN_VM_PACKAGE")
        .env_remove("AH_TEST_IN_VM_RUNTIME_ROOT");
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("run ah-harness-vm-test")
}

fn run_just_test_in_vm_with_env(envs: &[(&str, &str)]) -> Output {
    let mut command = Command::new("just");
    command
        .arg("test-in-vm")
        .current_dir(workspace_root())
        // The recipe guard is intentionally before any cargo invocation. These
        // markers keep scripts/nix-env.sh from entering the flake dev shell so
        // the test exercises only the Justfile guard.
        .env("IN_NIX_SHELL", "1")
        .env("AH_NIX_ENV_REENTERED", "1")
        .env_remove("AH_TEST_IN_VM_BACKEND")
        .env_remove("AH_TEST_IN_VM_ALLOW_MOCK");
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("run just test-in-vm")
}

fn write_command_log(test_name: &str, output: &Output) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "ah-harness-vm-{test_name}-{}-{unique}.log",
        std::process::id()
    ));
    let body = format!(
        "status: {:?}\n\n--- stdout ---\n{}\n--- stderr ---\n{}\n",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    fs::write(&path, body).expect("write command log");
    path
}

fn assert_status(output: &Output, expected: i32, log_path: &Path) {
    assert_eq!(
        output.status.code(),
        Some(expected),
        "unexpected exit status; full command log: {} ({} bytes)",
        log_path.display(),
        fs::metadata(log_path).map(|m| m.len()).unwrap_or(0),
    );
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[derive(Debug)]
struct FileSnapshot {
    exists: bool,
    len: u64,
    modified: Option<SystemTime>,
}

fn snapshot_file(path: &Path) -> FileSnapshot {
    match fs::metadata(path) {
        Ok(metadata) => FileSnapshot {
            exists: true,
            len: metadata.len(),
            modified: metadata.modified().ok(),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => FileSnapshot {
            exists: false,
            len: 0,
            modified: None,
        },
        Err(e) => panic!("stat {}: {}", path.display(), e),
    }
}

fn assert_file_unchanged(path: &Path, before: &FileSnapshot, log_path: &Path) {
    let after = snapshot_file(path);
    assert_eq!(
        after.exists,
        before.exists,
        "canonical JUnit path existence changed at {}; full command log: {}",
        path.display(),
        log_path.display(),
    );
    if before.exists {
        assert_eq!(
            after.len,
            before.len,
            "canonical JUnit path size changed at {}; full command log: {}",
            path.display(),
            log_path.display(),
        );
        assert_eq!(
            after.modified,
            before.modified,
            "canonical JUnit path mtime changed at {}; full command log: {}",
            path.display(),
            log_path.display(),
        );
    }
}

#[test]
fn just_test_in_vm_without_backend_fails_before_canonical_junit_path() {
    let canonical_junit = workspace_root().join("target/nextest/test-in-vm/junit.xml");
    let before = snapshot_file(&canonical_junit);

    let output = run_just_test_in_vm_with_env(&[]);
    let log_path = write_command_log("just-no-backend-guard", &output);

    assert_status(&output, 6, &log_path);
    let err = stderr(&output);
    assert!(
        err.contains("no real backend configured"),
        "stderr should explain missing real backend; full command log: {}",
        log_path.display(),
    );
    assert!(
        err.contains("just test-in-vm-smoke"),
        "stderr should point smoke users to the explicit smoke recipe; full command log: {}",
        log_path.display(),
    );
    assert_file_unchanged(&canonical_junit, &before, &log_path);
}

#[test]
fn just_test_in_vm_rejects_mock_even_with_env_opt_in_before_canonical_junit_path() {
    let canonical_junit = workspace_root().join("target/nextest/test-in-vm/junit.xml");
    let before = snapshot_file(&canonical_junit);

    let output = run_just_test_in_vm_with_env(&[
        ("AH_TEST_IN_VM_BACKEND", "mock"),
        ("AH_TEST_IN_VM_ALLOW_MOCK", "1"),
    ]);
    let log_path = write_command_log("just-mock-env-guard", &output);

    assert_status(&output, 7, &log_path);
    let err = stderr(&output);
    assert!(
        err.contains("refusing AH_TEST_IN_VM_BACKEND=mock"),
        "stderr should reject mock at the Justfile entry point; full command log: {}",
        log_path.display(),
    );
    assert!(
        err.contains("just test-in-vm-smoke"),
        "stderr should direct users to the smoke recipe; full command log: {}",
        log_path.display(),
    );
    assert_file_unchanged(&canonical_junit, &before, &log_path);
}

#[test]
fn test_in_vm_without_backend_refuses_to_look_like_full_suite_pass() {
    let ws = tempfile::tempdir().expect("workspace");
    let junit = ws.path().join("junit.xml");

    let output = run_harness([
        OsStr::new("test-in-vm"),
        OsStr::new("--workspace"),
        ws.path().as_os_str(),
        OsStr::new("--junit"),
        junit.as_os_str(),
    ]);
    let log_path = write_command_log("no-backend-refusal", &output);

    assert_status(&output, 6, &log_path);
    let err = stderr(&output);
    assert!(
        err.contains("no test-in-vm backend configured"),
        "stderr should explain missing backend; full command log: {}",
        log_path.display(),
    );
    assert!(
        err.contains("mock backend is only a harness smoke test"),
        "stderr should disambiguate mock from full-suite verification; full command log: {}",
        log_path.display(),
    );
    assert!(
        !junit.exists(),
        "refused run must not create a JUnit file at {}",
        junit.display(),
    );
}

#[test]
fn test_in_vm_mock_backend_requires_explicit_smoke_opt_in() {
    let ws = tempfile::tempdir().expect("workspace");
    let junit = ws.path().join("junit.xml");

    let output = run_harness([
        OsStr::new("test-in-vm"),
        OsStr::new("--workspace"),
        ws.path().as_os_str(),
        OsStr::new("--junit"),
        junit.as_os_str(),
        OsStr::new("--backend"),
        OsStr::new("mock"),
    ]);
    let log_path = write_command_log("mock-without-opt-in", &output);

    assert_status(&output, 7, &log_path);
    let err = stderr(&output);
    assert!(
        err.contains("refusing to run the mock backend"),
        "stderr should refuse implicit mock mode; full command log: {}",
        log_path.display(),
    );
    assert!(
        err.contains("AH_TEST_IN_VM_ALLOW_MOCK=1") && err.contains("--allow-mock-smoke"),
        "stderr should include both remediation paths; full command log: {}",
        log_path.display(),
    );
    assert!(
        !junit.exists(),
        "refused mock run must not create a JUnit file at {}",
        junit.display(),
    );
}

#[test]
fn test_in_vm_mock_backend_runs_only_with_cli_smoke_opt_in() {
    let ws = tempfile::tempdir().expect("workspace");
    let junit = ws.path().join("junit.xml");

    let output = run_harness([
        OsStr::new("test-in-vm"),
        OsStr::new("--workspace"),
        ws.path().as_os_str(),
        OsStr::new("--junit"),
        junit.as_os_str(),
        OsStr::new("--backend"),
        OsStr::new("mock"),
        OsStr::new("--allow-mock-smoke"),
    ]);
    let log_path = write_command_log("mock-cli-opt-in", &output);

    assert_status(&output, 0, &log_path);
    assert!(
        stderr(&output).contains("MOCK SMOKE ONLY"),
        "stderr should label the run as smoke-only; full command log: {}",
        log_path.display(),
    );
    assert!(
        stdout(&output).contains("test result: total=3 passed=3 failed=0 skipped=0"),
        "stdout should report the mock summary; full command log: {}",
        log_path.display(),
    );
    assert!(
        junit.exists(),
        "mock smoke run should write {}",
        junit.display()
    );
}

#[test]
fn test_in_vm_mock_backend_runs_with_env_smoke_opt_in() {
    let ws = tempfile::tempdir().expect("workspace");
    let junit = ws.path().join("junit.xml");

    let output = run_harness_with_mock_env([
        OsStr::new("test-in-vm"),
        OsStr::new("--workspace"),
        ws.path().as_os_str(),
        OsStr::new("--junit"),
        junit.as_os_str(),
        OsStr::new("--backend"),
        OsStr::new("mock"),
    ]);
    let log_path = write_command_log("mock-env-opt-in", &output);

    assert_status(&output, 0, &log_path);
    assert!(
        stderr(&output).contains("MOCK SMOKE ONLY"),
        "stderr should label the run as smoke-only; full command log: {}",
        log_path.display(),
    );
    assert!(
        junit.exists(),
        "mock smoke run should write {}",
        junit.display()
    );
}

#[test]
fn test_in_vm_dry_run_still_succeeds_without_backend() {
    let ws = tempfile::tempdir().expect("workspace");
    let junit = ws.path().join("junit.xml");

    let output = run_harness([
        OsStr::new("test-in-vm"),
        OsStr::new("--workspace"),
        ws.path().as_os_str(),
        OsStr::new("--junit"),
        junit.as_os_str(),
        OsStr::new("--dry-run"),
    ]);
    let log_path = write_command_log("dry-run-without-backend", &output);

    assert_status(&output, 0, &log_path);
    assert!(
        stdout(&output).contains("DRY RUN"),
        "dry run should print the validated plan; full command log: {}",
        log_path.display(),
    );
    assert!(
        stdout(&output).contains("disk_gib=320"),
        "dry run must expose the bounded workstation disk default; full command log: {}",
        log_path.display(),
    );
    assert!(
        !junit.exists(),
        "dry run should not create a JUnit file at {}",
        junit.display(),
    );
}

#[test]
fn test_in_vm_dry_run_rejects_disk_above_profile_ceiling() {
    let ws = tempfile::tempdir().expect("workspace");
    let output = run_harness([
        OsStr::new("test-in-vm"),
        OsStr::new("--workspace"),
        ws.path().as_os_str(),
        OsStr::new("--disk-gib"),
        OsStr::new("321"),
        OsStr::new("--dry-run"),
    ]);
    let log_path = write_command_log("disk-cap-rejection", &output);
    assert_status(&output, 3, &log_path);
    assert!(
        stderr(&output).contains("disk_gib=321") && stderr(&output).contains("disk_gib=320"),
        "cap rejection must report requested and maximum virtual sizes; full command log: {}",
        log_path.display()
    );
}

#[test]
fn test_in_vm_dry_run_rejects_underprovisioned_full_suite_disk() {
    let ws = tempfile::tempdir().expect("workspace");
    let output = run_harness([
        OsStr::new("test-in-vm"),
        OsStr::new("--workspace"),
        ws.path().as_os_str(),
        OsStr::new("--disk-gib"),
        OsStr::new("319"),
        OsStr::new("--dry-run"),
    ]);
    let log_path = write_command_log("full-suite-disk-floor", &output);
    assert_status(&output, 3, &log_path);
    let err = stderr(&output);
    assert!(
        err.contains("full-suite") && err.contains("minimum of 320 GiB"),
        "full-suite floor rejection must be actionable; full command log: {}",
        log_path.display()
    );
}

#[test]
fn test_in_vm_libvirt_reaches_real_vm_lifecycle_instead_of_hardcoded_refusal() {
    let ws = tempfile::tempdir().expect("workspace");
    let junit = ws.path().join("junit.xml");

    let output = run_harness_with_env(
        [
            OsStr::new("test-in-vm"),
            OsStr::new("--workspace"),
            ws.path().as_os_str(),
            OsStr::new("--junit"),
            junit.as_os_str(),
            OsStr::new("--backend"),
            OsStr::new("libvirt"),
        ],
        &[(
            "AH_TEST_IN_VM_PACKAGE",
            "__ah_harness_vm_missing_test_package__",
        )],
    );
    let log_path = write_command_log("libvirt-real-lifecycle", &output);

    assert_status(&output, 5, &log_path);
    let err = stderr(&output);
    assert!(
        err.contains("using local QEMU VM backend"),
        "stderr should identify the local VM backend; full command log: {}",
        log_path.display(),
    );
    assert!(
        err.contains("test-isolation stage Clone failed") || err.contains("stage Clone"),
        "stderr should fail from the real clone/build lifecycle, not a preflight refusal; full command log: {}",
        log_path.display(),
    );
    assert!(
        !err.contains("requires the M34 NixOS guest image"),
        "stderr must not contain the removed hard-coded libvirt refusal; full command log: {}",
        log_path.display(),
    );
    assert!(
        !junit.exists(),
        "failed real-backend startup must not create a JUnit file at {}",
        junit.display(),
    );
}
