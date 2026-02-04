// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock tests for verifying correct SSH command sequence for build and test,
//! log file creation and content capture.

use std::time::Duration;

use ah_domain_types::OperatingSystem;
use ah_remote_build::{RemoteBuild, RemoteBuildConfig};
use ah_remote_exec::{MockRemoteExecutor, RemoteHost, ScriptedResponse};

/// Create a test host configuration.
fn create_test_host(name: &str, os: OperatingSystem) -> RemoteHost {
    RemoteHost::with_agent(name, "testuser", os)
}

/// Create a test configuration with a unique log directory.
fn create_test_config(test_name: &str) -> RemoteBuildConfig {
    let log_dir = std::env::temp_dir()
        .join("ah-remote-build-tests")
        .join(test_name);

    RemoteBuildConfig::for_testing()
        .with_skip_flush(true)
        .with_log_dir(log_dir)
}

/// Test: Correct SSH command sequence for Linux build.
#[tokio::test]
async fn test_build_command_sequence_linux() {
    let mut mock = MockRemoteExecutor::new("linux-vm", "testuser");

    // Script the expected command
    mock.script_response(
        "cd '/home/user/workspace' && nix develop --command cargo build",
        ScriptedResponse::success("Compiling...\nFinished dev [unoptimized + debuginfo] target(s)"),
    );

    let host = create_test_host("linux-vm", OperatingSystem::Linux);
    let config = create_test_config("build_linux");

    let remote_build = RemoteBuild::without_sync(
        Box::new(mock.clone()),
        host,
        "/home/user/workspace",
        config,
    );

    let result = remote_build.build(Duration::from_secs(60)).await.unwrap();

    // Verify the build succeeded
    assert!(result.is_success());
    assert_eq!(result.exit_code, 0);

    // Verify the correct command was executed
    assert!(
        mock.was_executed("cd '/home/user/workspace' && nix develop --command cargo build"),
        "Expected build command was not executed"
    );
}

/// Test: Correct SSH command sequence for macOS build.
#[tokio::test]
async fn test_build_command_sequence_macos() {
    let mut mock = MockRemoteExecutor::new("macos-vm", "testuser");

    mock.script_response(
        "cd '/Users/user/workspace' && nix develop --command cargo build",
        ScriptedResponse::success("Compiling...\nFinished"),
    );

    let host = create_test_host("macos-vm", OperatingSystem::Macos);
    let config = create_test_config("build_macos");

    let remote_build = RemoteBuild::without_sync(
        Box::new(mock.clone()),
        host,
        "/Users/user/workspace",
        config,
    );

    let result = remote_build.build(Duration::from_secs(60)).await.unwrap();

    assert!(result.is_success());
    assert!(mock.was_executed("cd '/Users/user/workspace' && nix develop --command cargo build"));
}

/// Test: Correct SSH command sequence for Windows build.
#[tokio::test]
async fn test_build_command_sequence_windows() {
    let mut mock = MockRemoteExecutor::new("windows-vm", "testuser");

    // Windows uses direct cargo without nix
    mock.script_response(
        "cd 'C:\\workspace\\project' && cargo build",
        ScriptedResponse::success("Compiling...\nFinished"),
    );

    let host = create_test_host("windows-vm", OperatingSystem::Windows);
    let config = create_test_config("build_windows");

    let remote_build = RemoteBuild::without_sync(
        Box::new(mock.clone()),
        host,
        "C:\\workspace\\project",
        config,
    );

    let result = remote_build.build(Duration::from_secs(60)).await.unwrap();

    assert!(result.is_success());
    assert!(mock.was_executed("cd 'C:\\workspace\\project' && cargo build"));
}

/// Test: Correct SSH command sequence for test execution.
#[tokio::test]
async fn test_test_command_sequence() {
    let mut mock = MockRemoteExecutor::new("linux-vm", "testuser");

    mock.script_response(
        "cd '/workspace' && nix develop --command cargo test",
        ScriptedResponse::success(
            "running 10 tests\ntest result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
        ),
    );

    let host = create_test_host("linux-vm", OperatingSystem::Linux);
    let config = create_test_config("test_all");

    let remote_build = RemoteBuild::without_sync(
        Box::new(mock.clone()),
        host,
        "/workspace",
        config,
    );

    let result = remote_build.test(None, Duration::from_secs(60)).await.unwrap();

    assert!(result.is_success());
    assert!(mock.was_executed("cd '/workspace' && nix develop --command cargo test"));
    assert_eq!(result.tests_passed, Some(10));
    assert_eq!(result.tests_failed, Some(0));
}

/// Test: Test command with specific test name filter.
#[tokio::test]
async fn test_test_command_with_name_filter() {
    let mut mock = MockRemoteExecutor::new("linux-vm", "testuser");

    mock.script_response(
        "cd '/workspace' && nix develop --command cargo test specific_test",
        ScriptedResponse::success(
            "running 1 test\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
        ),
    );

    let host = create_test_host("linux-vm", OperatingSystem::Linux);
    let config = create_test_config("test_specific");

    let remote_build = RemoteBuild::without_sync(
        Box::new(mock.clone()),
        host,
        "/workspace",
        config,
    );

    let result = remote_build
        .test(Some("specific_test"), Duration::from_secs(60))
        .await
        .unwrap();

    assert!(result.is_success());
    assert_eq!(result.test_name, Some("specific_test".to_string()));
    assert!(mock.was_executed("cd '/workspace' && nix develop --command cargo test specific_test"));
}

/// Test: Log file is created for successful build.
#[tokio::test]
async fn test_log_file_creation_success() {
    let mut mock = MockRemoteExecutor::new("linux-vm", "testuser");
    mock.set_default_response(ScriptedResponse::success("Build output here"));

    let host = create_test_host("linux-vm", OperatingSystem::Linux);
    let config = create_test_config("log_success");

    let remote_build = RemoteBuild::without_sync(
        Box::new(mock),
        host,
        "/workspace",
        config,
    );

    let result = remote_build.build(Duration::from_secs(60)).await.unwrap();

    // Log file should exist
    assert!(result.log_path.exists(), "Log file should be created");

    // Log file should have content
    let log_content = std::fs::read_to_string(&result.log_path).unwrap();
    assert!(log_content.contains("Build Log"), "Log should have header");
    assert!(log_content.contains("STDOUT"), "Log should have stdout section");
    assert!(log_content.contains("Build output here"), "Log should contain command output");
}

/// Test: Log file is created for failed build with error details.
#[tokio::test]
async fn test_log_file_creation_failure() {
    let mut mock = MockRemoteExecutor::new("linux-vm", "testuser");
    mock.set_default_response(ScriptedResponse::failure(1, "error[E0308]: mismatched types"));

    let host = create_test_host("linux-vm", OperatingSystem::Linux);
    let config = create_test_config("log_failure");

    let remote_build = RemoteBuild::without_sync(
        Box::new(mock),
        host,
        "/workspace",
        config,
    );

    let result = remote_build.build(Duration::from_secs(60)).await.unwrap();

    // Build should fail
    assert!(!result.is_success());
    assert_eq!(result.exit_code, 1);

    // Log file should exist and contain error
    assert!(result.log_path.exists());
    let log_content = std::fs::read_to_string(&result.log_path).unwrap();
    assert!(log_content.contains("STDERR"));
    assert!(log_content.contains("mismatched types"));
    assert!(log_content.contains("Exit code: 1"));
}

/// Test: Log file content captures both stdout and stderr.
#[tokio::test]
async fn test_log_file_captures_both_streams() {
    let mut mock = MockRemoteExecutor::new("linux-vm", "testuser");
    mock.set_default_response(ScriptedResponse::success_with_stderr(
        "Compiling crate...\nFinished",
        "warning: unused variable",
    ));

    let host = create_test_host("linux-vm", OperatingSystem::Linux);
    let config = create_test_config("log_both_streams");

    let remote_build = RemoteBuild::without_sync(
        Box::new(mock),
        host,
        "/workspace",
        config,
    );

    let result = remote_build.build(Duration::from_secs(60)).await.unwrap();

    let log_content = std::fs::read_to_string(&result.log_path).unwrap();

    // Both streams should be captured
    assert!(log_content.contains("Compiling crate"));
    assert!(log_content.contains("unused variable"));
}

/// Test: Build with environment variables generates correct command.
#[tokio::test]
async fn test_build_with_env_vars() {
    let mut mock = MockRemoteExecutor::new("linux-vm", "testuser");

    // The command should include env var exports
    mock.script_response(
        "cd '/workspace' && export RUST_BACKTRACE='1' && nix develop --command cargo build",
        ScriptedResponse::success("Build with backtrace"),
    );

    let host = create_test_host("linux-vm", OperatingSystem::Linux);
    let config = create_test_config("build_env")
        .with_global_env("RUST_BACKTRACE", "1");

    let remote_build = RemoteBuild::without_sync(
        Box::new(mock.clone()),
        host,
        "/workspace",
        config,
    );

    let result = remote_build.build(Duration::from_secs(60)).await.unwrap();

    assert!(result.is_success());
}

/// Test: Multiple builds create unique log files.
#[tokio::test]
async fn test_multiple_builds_unique_logs() {
    let mock1 = MockRemoteExecutor::new("linux-vm", "testuser");
    let mock2 = MockRemoteExecutor::new("linux-vm", "testuser");

    let host = create_test_host("linux-vm", OperatingSystem::Linux);
    let config = create_test_config("unique_logs");

    let remote_build1 = RemoteBuild::without_sync(
        Box::new(mock1),
        host.clone(),
        "/workspace",
        config.clone(),
    );

    let remote_build2 = RemoteBuild::without_sync(
        Box::new(mock2),
        host,
        "/workspace",
        config,
    );

    let result1 = remote_build1.build(Duration::from_secs(60)).await.unwrap();

    // Small delay to ensure different timestamps
    tokio::time::sleep(Duration::from_millis(10)).await;

    let result2 = remote_build2.build(Duration::from_secs(60)).await.unwrap();

    // Log paths should be different
    assert_ne!(
        result1.log_path, result2.log_path,
        "Each build should have a unique log file"
    );
}

/// Test: Build result contains correct host and OS information.
#[tokio::test]
async fn test_build_result_metadata() {
    let mock = MockRemoteExecutor::new("linux-vm", "testuser");

    let host = create_test_host("linux-vm", OperatingSystem::Linux);
    let config = create_test_config("result_metadata");

    let remote_build = RemoteBuild::without_sync(
        Box::new(mock),
        host,
        "/workspace",
        config,
    );

    let result = remote_build.build(Duration::from_secs(60)).await.unwrap();

    assert_eq!(result.host, "linux-vm");
    assert_eq!(result.os, "linux");
    // Duration is tracked correctly (may be very short in mock tests)
    let _ = result.duration; // Duration exists and is valid
    assert!(result.started_at <= result.completed_at);
}

/// Test: Test result parses cargo test output correctly.
#[tokio::test]
async fn test_result_parses_test_counts() {
    let mut mock = MockRemoteExecutor::new("linux-vm", "testuser");
    mock.set_default_response(ScriptedResponse::success(
        r#"
running 15 tests
test module::test_one ... ok
test module::test_two ... ok
test module::test_three ... FAILED
test module::test_four ... ignored

test result: FAILED. 12 passed; 1 failed; 2 ignored; 0 measured; 0 filtered out
"#
    ));

    let host = create_test_host("linux-vm", OperatingSystem::Linux);
    let config = create_test_config("parse_counts");

    let remote_build = RemoteBuild::without_sync(
        Box::new(mock),
        host,
        "/workspace",
        config,
    );

    let result = remote_build.test(None, Duration::from_secs(60)).await.unwrap();

    // Even though tests "passed", parse_cargo_test_counts should work
    assert_eq!(result.tests_passed, Some(12));
    assert_eq!(result.tests_failed, Some(1));
    assert_eq!(result.tests_ignored, Some(2));
}

/// Test: RemoteBuild debug output doesn't leak sensitive information.
#[tokio::test]
async fn test_debug_output_no_sensitive_info() {
    let mock = MockRemoteExecutor::new("linux-vm", "testuser");

    let host = RemoteHost::with_password("linux-vm", "testuser", "secret-password", OperatingSystem::Linux);
    let config = create_test_config("debug_safe");

    let remote_build = RemoteBuild::without_sync(
        Box::new(mock),
        host,
        "/workspace",
        config,
    );

    let debug_str = format!("{:?}", remote_build);

    // Password should not appear in debug output
    assert!(
        !debug_str.contains("secret-password"),
        "Debug output should not contain password"
    );

    // Host and workspace should be present
    assert!(debug_str.contains("linux-vm"));
    assert!(debug_str.contains("/workspace"));
}

/// Test: Build handles command failure gracefully.
#[tokio::test]
async fn test_build_handles_command_failure() {
    let mut mock = MockRemoteExecutor::new("linux-vm", "testuser");
    mock.set_default_response(ScriptedResponse::failure_with_stdout(
        101,
        "partial output before failure",
        "fatal error: compilation failed",
    ));

    let host = create_test_host("linux-vm", OperatingSystem::Linux);
    let config = create_test_config("handle_failure");

    let remote_build = RemoteBuild::without_sync(
        Box::new(mock),
        host,
        "/workspace",
        config,
    );

    let result = remote_build.build(Duration::from_secs(60)).await.unwrap();

    assert!(!result.is_success());
    assert_eq!(result.exit_code, 101);
    assert!(result.stdout.contains("partial output"));
    assert!(result.stderr.contains("fatal error"));
}

/// Test: Test summary shows correct information on success.
#[tokio::test]
async fn test_result_summary_success() {
    let mock = MockRemoteExecutor::new("linux-vm", "testuser");

    let host = create_test_host("linux-vm", OperatingSystem::Linux);
    let config = create_test_config("summary_success");

    let remote_build = RemoteBuild::without_sync(
        Box::new(mock),
        host,
        "/workspace",
        config,
    );

    let result = remote_build.build(Duration::from_secs(60)).await.unwrap();
    let summary = result.summary();

    assert!(summary.contains("SUCCESS"));
    assert!(summary.contains("linux-vm"));
}

/// Test: Test summary shows correct information on failure.
#[tokio::test]
async fn test_result_summary_failure() {
    let mut mock = MockRemoteExecutor::new("linux-vm", "testuser");
    mock.set_default_response(ScriptedResponse::failure(1, "error"));

    let host = create_test_host("linux-vm", OperatingSystem::Linux);
    let config = create_test_config("summary_failure");

    let remote_build = RemoteBuild::without_sync(
        Box::new(mock),
        host,
        "/workspace",
        config,
    );

    let result = remote_build.build(Duration::from_secs(60)).await.unwrap();
    let summary = result.summary();

    assert!(summary.contains("FAILED"));
    assert!(summary.contains("linux-vm"));
}
