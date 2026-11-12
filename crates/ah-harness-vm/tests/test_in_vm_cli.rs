// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression coverage for the `ah-harness-vm-test test-in-vm` operator
//! surface. These tests keep mock mode explicit so a passing mock JUnit
//! file cannot be mistaken for full AH suite verification.

use ah_process_output::ReliableOutput;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

fn harness_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah-harness-vm-test"))
}

/// Repository root, in a form that survives being handed to a shell.
///
/// `std::fs::canonicalize` returns a `\\?\`-prefixed *verbatim* path on
/// Windows, and the tests below pass this root (or paths under it) into `bash`
/// and `just`. A verbatim path does not survive that trip — the shell strips
/// the prefix and the separators, leaving
/// `?D:ahdevagent-harborscriptslibdetect-fuse.sh: No such file or directory`.
/// `dunce::canonicalize` returns the plain `D:\...` form whenever that names
/// the same file, and falls back to the verbatim form only for paths that
/// genuinely require it. On Unix it is a re-export of `fs::canonicalize`, so
/// the value is unchanged there.
fn workspace_root() -> PathBuf {
    dunce::canonicalize(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join(".."))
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
        .reliable_output()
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
        .reliable_output()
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
    command.reliable_output().expect("run ah-harness-vm-test")
}

fn run_just_test_in_vm_with_env(envs: &[(&str, &str)]) -> Output {
    run_just_test_in_vm_args_with_env(std::iter::empty::<&str>(), envs)
}

fn run_just_test_in_vm_args_with_env<I, S>(args: I, envs: &[(&str, &str)]) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = Command::new("just");
    command
        .arg("test-in-vm")
        .args(args)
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
    command.reliable_output().expect("run just test-in-vm")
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
fn test_in_vm_dry_run_preserves_exact_nextest_arguments_after_separator() {
    let ws = tempfile::tempdir().expect("workspace");
    let output = run_harness([
        OsStr::new("test-in-vm"),
        OsStr::new("--workspace"),
        ws.path().as_os_str(),
        OsStr::new("--dry-run"),
        OsStr::new("agentharborfs-fuse-host"),
        OsStr::new("--"),
        OsStr::new("--features"),
        OsStr::new("fuse"),
        OsStr::new("--test"),
        OsStr::new("target with spaces"),
        OsStr::new("-E"),
        OsStr::new("test(negative_dentry_does_not_outlive_create)"),
        OsStr::new("--help"),
    ]);
    let log_path = write_command_log("dry-run-nextest-argv", &output);

    assert_status(&output, 0, &log_path);
    let out = stdout(&output);
    assert!(
        out.contains(
            "guest-cmd: 'scripts/run-test-suite.sh' 'cargo' 'nextest' 'run' '--message-format' 'libtest-json' '-p' 'agentharborfs-fuse-host' '--features' 'fuse' '--test' 'target with spaces' '-E' 'test(negative_dentry_does_not_outlive_create)' '--help'"
        ),
        "dry run must show every nextest argv element in order; full command log: {}",
        log_path.display()
    );
}

#[test]
fn test_in_vm_rejects_empty_nextest_separator() {
    let ws = tempfile::tempdir().expect("workspace");
    let output = run_harness([
        OsStr::new("test-in-vm"),
        OsStr::new("--workspace"),
        ws.path().as_os_str(),
        OsStr::new("--dry-run"),
        OsStr::new("--"),
    ]);
    let log_path = write_command_log("empty-nextest-separator", &output);

    assert_status(&output, 2, &log_path);
    assert!(
        stderr(&output).contains("must be followed by at least one nextest argument"),
        "bare separator must be rejected before any VM work; full command log: {}",
        log_path.display()
    );
}

#[test]
fn test_in_vm_requires_separator_before_nextest_flags() {
    let ws = tempfile::tempdir().expect("workspace");
    let output = run_harness([
        OsStr::new("test-in-vm"),
        OsStr::new("--workspace"),
        ws.path().as_os_str(),
        OsStr::new("--dry-run"),
        OsStr::new("agentharborfs-fuse-host"),
        OsStr::new("--features"),
        OsStr::new("fuse"),
    ]);
    let log_path = write_command_log("nextest-flag-without-separator", &output);

    assert_status(&output, 2, &log_path);
    assert!(
        stderr(&output).contains("pass cargo-nextest arguments after `--`"),
        "ambiguous flag must explain the structured boundary; full command log: {}",
        log_path.display()
    );
}

#[test]
fn test_in_vm_rejects_conflicting_package_selectors() {
    let ws = tempfile::tempdir().expect("workspace");
    let output = run_harness([
        OsStr::new("test-in-vm"),
        OsStr::new("--workspace"),
        ws.path().as_os_str(),
        OsStr::new("--dry-run"),
        OsStr::new("agentharborfs-fuse-host"),
        OsStr::new("--"),
        OsStr::new("-p"),
        OsStr::new("agentharborfs-core"),
    ]);
    let log_path = write_command_log("conflicting-package-selectors", &output);

    assert_status(&output, 3, &log_path);
    assert!(
        stderr(&output).contains("the harness owns package selection"),
        "ambiguous package selection must fail validation; full command log: {}",
        log_path.display()
    );
}

#[test]
fn test_in_vm_rejects_nextest_package_selector_against_implicit_workspace() {
    let ws = tempfile::tempdir().expect("workspace");
    let output = run_harness([
        OsStr::new("test-in-vm"),
        OsStr::new("--workspace"),
        ws.path().as_os_str(),
        OsStr::new("--dry-run"),
        OsStr::new("--"),
        OsStr::new("--package=agentharborfs-core"),
    ]);
    let log_path = write_command_log("package-selector-against-workspace", &output);

    assert_status(&output, 3, &log_path);
    assert!(
        stderr(&output)
            .contains("use the optional positional crate selector or omit it for the workspace"),
        "implicit workspace selection must not be combined with a second package surface; full command log: {}",
        log_path.display()
    );
}

#[test]
fn test_in_vm_rejects_package_and_profile_aliases_owned_by_harness() {
    let ws = tempfile::tempdir().expect("workspace");
    for (argument, expected) in [
        ("--all", "the harness owns package selection"),
        (
            "--exclude=agentharborfs-core",
            "the harness owns package selection",
        ),
        (
            "-Pci",
            "the harness owns nextest output/profile configuration",
        ),
        (
            "--message-format-version=0.1",
            "the harness owns nextest output/profile configuration",
        ),
    ] {
        let output = run_harness([
            OsStr::new("test-in-vm"),
            OsStr::new("--workspace"),
            ws.path().as_os_str(),
            OsStr::new("--dry-run"),
            OsStr::new("agentharborfs-fuse-host"),
            OsStr::new("--"),
            OsStr::new(argument),
        ]);
        let log_path = write_command_log(
            &format!("owned-nextest-alias-{}", argument.replace(['-', '='], "_")),
            &output,
        );

        assert_status(&output, 3, &log_path);
        assert!(
            stderr(&output).contains(expected),
            "{argument} must not override harness-owned selection/output; full command log: {}",
            log_path.display()
        );
    }
}

#[test]
fn required_fuse_mode_turns_shared_detector_skip_reason_into_exit_70() {
    let root = workspace_root();
    let detector = root.join("scripts/lib/detect-fuse.sh");
    let output = Command::new("bash")
        .args([
            OsStr::new("-c"),
            OsStr::new(
                "set -euo pipefail\n. \"$1\"\nexport AH_TEST_FUSE_REQUIRED=1\nexport AH_TEST_FUSE_UNAVAILABLE='forced unavailable reason'\nah_require_fuse_if_requested\n",
            ),
            OsStr::new("required-fuse-test"),
            detector.as_os_str(),
        ])
        .reliable_output()
        .expect("execute mandatory FUSE helper");
    let log_path = write_command_log("required-fuse-exit-70", &output);

    assert_status(&output, 70, &log_path);
    assert!(
        stderr(&output).contains(
            "AH_TEST_FUSE_REQUIRED=1 but FUSE preflight reported: forced unavailable reason"
        ),
        "mandatory mode must report the underlying skip reason; full command log: {}",
        log_path.display()
    );
    let wrapper = fs::read_to_string(root.join("scripts/run-test-suite.sh"))
        .expect("read shared test wrapper");
    assert!(
        wrapper.contains("ah_require_fuse_if_requested || exit $?"),
        "the production suite wrapper must invoke the executable fail-closed helper; full command log: {}",
        log_path.display()
    );
}

#[cfg(unix)]
#[test]
fn just_test_in_vm_forwards_shell_metacharacters_as_literal_argv() {
    use std::os::unix::fs::PermissionsExt as _;

    let temp = tempfile::tempdir().expect("fake cargo directory");
    let fake_cargo = temp.path().join("cargo");
    let argv_log = temp.path().join("cargo-argv.bin");
    let sentinel = temp.path().join("shell-injection-sentinel");
    fs::write(
        &fake_cargo,
        "#!/usr/bin/env bash\nset -euo pipefail\nprintf '%s\\0' \"$@\" >\"$AH_FAKE_CARGO_ARGV_LOG\"\n",
    )
    .expect("write fake cargo");
    fs::set_permissions(&fake_cargo, fs::Permissions::from_mode(0o755))
        .expect("make fake cargo executable");
    let inherited_path = std::env::var("PATH").expect("PATH");
    let path = format!("{}:{inherited_path}", temp.path().display());
    let payload = format!("fuse; touch {}", sentinel.display());
    let output = run_just_test_in_vm_args_with_env(
        [
            "agentharborfs-fuse-host",
            "--",
            "--features",
            payload.as_str(),
            "--test",
            "target with spaces",
        ],
        &[
            ("AH_TEST_IN_VM_BACKEND", "libvirt"),
            (
                "AH_FAKE_CARGO_ARGV_LOG",
                argv_log.to_str().expect("UTF-8 log path"),
            ),
            ("PATH", &path),
        ],
    );
    let log_path = write_command_log("just-literal-argv", &output);

    assert_status(&output, 0, &log_path);
    assert!(
        !sentinel.exists(),
        "metacharacters must not execute in the Just shell; full command log: {}",
        log_path.display()
    );
    let actual: Vec<String> = fs::read(&argv_log)
        .expect("read fake cargo argv")
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty())
        .map(|field| String::from_utf8(field.to_vec()).expect("UTF-8 cargo argv"))
        .collect();
    let root = workspace_root();
    assert_eq!(
        actual,
        vec![
            "run".to_string(),
            "-q".to_string(),
            "-p".to_string(),
            "ah-harness-vm".to_string(),
            "--bin".to_string(),
            "ah-harness-vm-test".to_string(),
            "--".to_string(),
            "test-in-vm".to_string(),
            "--workspace".to_string(),
            root.display().to_string(),
            "--junit".to_string(),
            root.join("target/nextest/test-in-vm/junit.xml").display().to_string(),
            "--backend".to_string(),
            "libvirt".to_string(),
            "agentharborfs-fuse-host".to_string(),
            "--".to_string(),
            "--features".to_string(),
            payload,
            "--test".to_string(),
            "target with spaces".to_string(),
        ],
        "Just must preserve exact argv boundaries; full command log: {}",
        log_path.display()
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

/// The safety-prompt test options (layer-1 nonce, extra guest closures,
/// artifact collection) reach the validated plan and are shown by a dry run.
// The Nix store exists only on the Unix hosts that run the dev shell.
#[cfg(unix)]
#[test]
fn test_in_vm_dry_run_shows_safety_nonce_closures_and_artifacts() {
    let ws = tempfile::tempdir().expect("workspace");
    // Any existing store path will do: a dry run validates, never copies.
    let store_path = fs::read_dir("/nix/store")
        .ok()
        .and_then(|mut entries| entries.find_map(|e| e.ok()))
        .map(|e| e.path())
        .expect("a /nix/store entry (tests run in the Nix dev shell)");
    let nonce = "0123456789abcdef0123456789abcdef";
    let output = run_harness([
        OsStr::new("test-in-vm"),
        OsStr::new("--workspace"),
        ws.path().as_os_str(),
        OsStr::new("--dry-run"),
        OsStr::new("--safety-nonce"),
        OsStr::new(nonce),
        OsStr::new("--guest-closure"),
        store_path.as_os_str(),
        OsStr::new("--collect-artifact"),
        OsStr::new("target/safety-harness-evidence"),
        OsStr::new("--collect-artifact"),
        OsStr::new("/home/agent/screens"),
        OsStr::new("--artifacts-dir"),
        OsStr::new("/srv/artifacts"),
        OsStr::new("ah-safety-harness"),
    ]);
    let log_path = write_command_log("dry-run-safety-options", &output);

    assert_status(&output, 0, &log_path);
    let out = stdout(&output);
    for expected in [
        "safety-nonce: 01234567...".to_string(),
        format!("guest-closure: {}", store_path.display()),
        "collect-artifact: /home/agent/agent-harbor/target/safety-harness-evidence -> /srv/artifacts/"
            .to_string(),
        "collect-artifact: /home/agent/screens -> /srv/artifacts/".to_string(),
    ] {
        assert!(
            out.contains(&expected),
            "dry run must show {expected:?}; full command log: {}",
            log_path.display()
        );
    }
    assert!(
        !out.contains(nonce),
        "the dry run must not print the whole nonce; full command log: {}",
        log_path.display()
    );
}

/// `--stage-timeout-mins` is the per-stage budget, and the default stays 30
/// minutes when it is not passed.
///
/// The budget covers the guest's cold-cache `cargo test --no-run` as well as
/// the tests themselves, so a large test target needs more than the default
/// and the harness otherwise reports `ssh command timed out` — a message that
/// reads like a test failure and is not one. The default is pinned here so
/// raising it stays an explicit, per-run decision.
#[test]
fn test_in_vm_stage_timeout_is_thirty_minutes_by_default_and_overridable() {
    let ws = tempfile::tempdir().expect("workspace");
    let base = [
        OsStr::new("test-in-vm"),
        OsStr::new("--workspace"),
        ws.path().as_os_str(),
        OsStr::new("--dry-run"),
    ];

    let output = run_harness(base);
    let log_path = write_command_log("dry-run-default-stage-timeout", &output);
    assert_status(&output, 0, &log_path);
    assert!(
        stdout(&output).contains("stage-timeout: 1800s"),
        "the default per-stage timeout must stay 30 minutes; full command log: {}",
        log_path.display()
    );

    let mut raised: Vec<&OsStr> = base.to_vec();
    raised.push(OsStr::new("--stage-timeout-mins"));
    raised.push(OsStr::new("90"));
    let output = run_harness(raised);
    let log_path = write_command_log("dry-run-raised-stage-timeout", &output);
    assert_status(&output, 0, &log_path);
    assert!(
        stdout(&output).contains("stage-timeout: 5400s"),
        "--stage-timeout-mins 90 must be 5400 seconds; full command log: {}",
        log_path.display()
    );

    for (label, value, expected) in [
        ("zero", "0", "must be at least 1"),
        ("not-an-integer", "soon", "not an integer"),
    ] {
        let mut bad: Vec<&OsStr> = base.to_vec();
        bad.push(OsStr::new("--stage-timeout-mins"));
        bad.push(OsStr::new(value));
        let output = run_harness(bad);
        let log_path = write_command_log(&format!("stage-timeout-{label}"), &output);
        assert_status(&output, 2, &log_path);
        assert!(
            stderr(&output).contains(expected),
            "--stage-timeout-mins {value} must be rejected with {expected:?}; full command \
             log: {}",
            log_path.display()
        );
    }
}

/// Invalid safety options are rejected at validation, before any VM work.
#[test]
fn test_in_vm_rejects_invalid_safety_and_artifact_options() {
    let ws = tempfile::tempdir().expect("workspace");
    let cases: [(&str, &[&str], &str); 5] = [
        (
            "short-nonce",
            &["--safety-nonce", "abc"],
            "invalid safety nonce",
        ),
        (
            "uppercase-nonce",
            &["--safety-nonce", "0123456789ABCDEF0123456789ABCDEF"],
            "invalid safety nonce",
        ),
        (
            "closure-outside-store",
            &["--guest-closure", "/usr/bin/env"],
            "expected a normalized /nix/store/<hash>-<name> path",
        ),
        (
            "artifact-parent-escape",
            &["--collect-artifact", "target/../../etc"],
            "expected a normalized path without `.` or `..`",
        ),
        (
            "artifact-name-collision",
            &[
                "--collect-artifact",
                "a/screens",
                "--collect-artifact",
                "b/screens",
            ],
            "share a file name",
        ),
    ];
    for (label, flags, message) in cases {
        let mut args = vec![
            OsStr::new("test-in-vm").to_os_string(),
            OsStr::new("--workspace").to_os_string(),
            ws.path().as_os_str().to_os_string(),
            OsStr::new("--dry-run").to_os_string(),
        ];
        args.extend(flags.iter().map(|f| OsStr::new(f).to_os_string()));
        args.push(OsStr::new("ah-safety-harness").to_os_string());
        let output = run_harness(&args);
        let log_path = write_command_log(&format!("invalid-safety-option-{label}"), &output);
        assert_status(&output, 3, &log_path);
        assert!(
            stderr(&output).contains(message),
            "{label}: expected {message:?}; full command log: {}",
            log_path.display()
        );
    }
}
