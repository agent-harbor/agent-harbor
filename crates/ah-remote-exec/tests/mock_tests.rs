// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for MockRemoteExecutor.
//!
//! These tests verify the mock executor's scripted response handling,
//! command recording, timeout simulation, and retry path behavior.

use ah_remote_exec::{MockRemoteExecutor, RemoteExecError, RemoteExecutor, ScriptedResponse};
use std::time::Duration;

/// Test basic command execution with scripted success response.
#[tokio::test]
async fn test_mock_success_response() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response("echo hello", ScriptedResponse::success("hello\n"));

    let output = mock.exec("echo hello", Duration::from_secs(30)).await.unwrap();

    assert!(output.is_success());
    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stdout, "hello\n");
    assert_eq!(output.stdout_trimmed(), "hello");
    assert!(output.stderr.is_empty());
}

/// Test command execution with scripted failure response.
#[tokio::test]
async fn test_mock_failure_response() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        "bad_command",
        ScriptedResponse::failure(127, "command not found\n"),
    );

    let output = mock.exec("bad_command", Duration::from_secs(30)).await.unwrap();

    assert!(!output.is_success());
    assert_eq!(output.exit_code, 127);
    assert_eq!(output.stderr_trimmed(), "command not found");
}

/// Test command execution with scripted failure that includes both stdout and stderr.
#[tokio::test]
async fn test_mock_failure_with_stdout() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        "partial_cmd",
        ScriptedResponse::failure_with_stdout(1, "partial output", "error occurred"),
    );

    let output = mock.exec("partial_cmd", Duration::from_secs(30)).await.unwrap();

    assert!(!output.is_success());
    assert_eq!(output.exit_code, 1);
    assert_eq!(output.stdout, "partial output");
    assert_eq!(output.stderr, "error occurred");
}

/// Test simulated timeout.
#[tokio::test]
async fn test_mock_timeout() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response("slow_cmd", ScriptedResponse::timeout());

    let result = mock.exec("slow_cmd", Duration::from_secs(30)).await;

    assert!(result.is_err());
    match result.unwrap_err() {
        RemoteExecError::CommandTimeout(duration) => {
            assert_eq!(duration, Duration::from_secs(30));
        }
        err => panic!("Expected CommandTimeout, got: {:?}", err),
    }
}

/// Test simulated connection error.
#[tokio::test]
async fn test_mock_connection_error() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        "any_cmd",
        ScriptedResponse::connection_error("Connection refused"),
    );

    let result = mock.exec("any_cmd", Duration::from_secs(30)).await;

    assert!(result.is_err());
    match result.unwrap_err() {
        RemoteExecError::ConnectionFailed { host, message } => {
            assert_eq!(host, "test-host");
            assert!(message.contains("Connection refused"));
        }
        err => panic!("Expected ConnectionFailed, got: {:?}", err),
    }
}

/// Test simulated authentication error.
#[tokio::test]
async fn test_mock_auth_error() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response("any_cmd", ScriptedResponse::auth_error("Invalid password"));

    let result = mock.exec("any_cmd", Duration::from_secs(30)).await;

    assert!(result.is_err());
    match result.unwrap_err() {
        RemoteExecError::AuthenticationFailed {
            host,
            user,
            message,
        } => {
            assert_eq!(host, "test-host");
            assert_eq!(user, "testuser");
            assert!(message.contains("Invalid password"));
        }
        err => panic!("Expected AuthenticationFailed, got: {:?}", err),
    }
}

/// Test transient error simulation with eventual success.
#[tokio::test]
async fn test_mock_transient_error_then_success() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        "flaky_cmd",
        ScriptedResponse::transient_then(
            2, // Fail 2 times
            "Connection reset by peer",
            ScriptedResponse::success("success!"),
        ),
    );

    // First two calls should fail with transient error.
    let result1 = mock.exec("flaky_cmd", Duration::from_secs(30)).await;
    assert!(result1.is_err());
    assert!(result1.unwrap_err().is_transient());

    let result2 = mock.exec("flaky_cmd", Duration::from_secs(30)).await;
    assert!(result2.is_err());
    assert!(result2.unwrap_err().is_transient());

    // Third call should succeed.
    let result3 = mock.exec("flaky_cmd", Duration::from_secs(30)).await;
    assert!(result3.is_ok());
    assert_eq!(result3.unwrap().stdout, "success!");
}

/// Test transient error simulation with eventual failure.
#[tokio::test]
async fn test_mock_transient_error_then_failure() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        "really_bad_cmd",
        ScriptedResponse::transient_then(
            1, // Fail 1 time
            "Network timeout",
            ScriptedResponse::failure(1, "actual error"),
        ),
    );

    // First call fails with transient error.
    let result1 = mock.exec("really_bad_cmd", Duration::from_secs(30)).await;
    assert!(result1.is_err());
    assert!(result1.unwrap_err().is_transient());

    // Second call fails with the actual error.
    let result2 = mock.exec("really_bad_cmd", Duration::from_secs(30)).await;
    assert!(result2.is_ok());
    let output = result2.unwrap();
    assert!(!output.is_success());
    assert_eq!(output.exit_code, 1);
    assert_eq!(output.stderr, "actual error");
}

/// Test default response for unscripted commands.
#[tokio::test]
async fn test_mock_default_response() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.set_default_response(ScriptedResponse::success("default output"));

    // Unscripted commands should use the default response.
    let output1 = mock.exec("unknown_cmd1", Duration::from_secs(30)).await.unwrap();
    assert_eq!(output1.stdout, "default output");

    let output2 = mock.exec("unknown_cmd2", Duration::from_secs(30)).await.unwrap();
    assert_eq!(output2.stdout, "default output");
}

/// Test command recording.
#[tokio::test]
async fn test_mock_command_recording() {
    let mock = MockRemoteExecutor::new("test-host", "testuser");

    mock.exec("command1", Duration::from_secs(30)).await.unwrap();
    mock.exec("command2", Duration::from_secs(30)).await.unwrap();
    mock.exec("command1", Duration::from_secs(30)).await.unwrap();

    let commands = mock.recorded_commands();
    assert_eq!(commands.len(), 3);
    assert_eq!(commands[0], "command1");
    assert_eq!(commands[1], "command2");
    assert_eq!(commands[2], "command1");
}

/// Test was_executed helper.
#[tokio::test]
async fn test_mock_was_executed() {
    let mock = MockRemoteExecutor::new("test-host", "testuser");

    mock.exec("executed_cmd", Duration::from_secs(30)).await.unwrap();

    assert!(mock.was_executed("executed_cmd"));
    assert!(!mock.was_executed("not_executed_cmd"));
}

/// Test execution_count helper.
#[tokio::test]
async fn test_mock_execution_count() {
    let mock = MockRemoteExecutor::new("test-host", "testuser");

    mock.exec("cmd_a", Duration::from_secs(30)).await.unwrap();
    mock.exec("cmd_b", Duration::from_secs(30)).await.unwrap();
    mock.exec("cmd_a", Duration::from_secs(30)).await.unwrap();
    mock.exec("cmd_a", Duration::from_secs(30)).await.unwrap();

    assert_eq!(mock.execution_count("cmd_a"), 3);
    assert_eq!(mock.execution_count("cmd_b"), 1);
    assert_eq!(mock.execution_count("cmd_c"), 0);
}

/// Test clear_recorded.
#[tokio::test]
async fn test_mock_clear_recorded() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");

    mock.exec("cmd1", Duration::from_secs(30)).await.unwrap();
    mock.exec("cmd2", Duration::from_secs(30)).await.unwrap();
    assert_eq!(mock.recorded_commands().len(), 2);

    mock.clear_recorded();
    assert_eq!(mock.recorded_commands().len(), 0);
}

/// Test is_reachable.
#[tokio::test]
async fn test_mock_reachability() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");

    // Should be reachable by default.
    assert!(mock.is_reachable(Duration::from_secs(5)).await.unwrap());

    // Set unreachable.
    mock.set_reachable(false);
    assert!(!mock.is_reachable(Duration::from_secs(5)).await.unwrap());

    // Set reachable again.
    mock.set_reachable(true);
    assert!(mock.is_reachable(Duration::from_secs(5)).await.unwrap());
}

/// Test host and username accessors.
#[tokio::test]
async fn test_mock_accessors() {
    let mock = MockRemoteExecutor::new("my-server", "myuser");

    assert_eq!(mock.host(), "my-server");
    assert_eq!(mock.username(), "myuser");
    assert_eq!(mock.description(), "myuser@my-server");
}

/// Test file copy operations.
#[tokio::test]
async fn test_mock_file_copy() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");

    // Add a file to the remote mock filesystem.
    mock.add_file("/remote/test.txt", b"remote file content".to_vec());

    // Create a temporary directory for testing.
    let temp_dir = tempfile::tempdir().unwrap();
    let local_download = temp_dir.path().join("downloaded.txt");

    // Copy from remote to local.
    mock.copy_from("/remote/test.txt", &local_download).await.unwrap();

    let content = std::fs::read_to_string(&local_download).unwrap();
    assert_eq!(content, "remote file content");

    // Create a local file to upload.
    let local_upload = temp_dir.path().join("upload.txt");
    std::fs::write(&local_upload, "local file content").unwrap();

    // Copy to remote.
    mock.copy_to(&local_upload, "/remote/uploaded.txt").await.unwrap();
}

/// Test file copy failure - remote file not found.
#[tokio::test]
async fn test_mock_file_copy_not_found() {
    let mock = MockRemoteExecutor::new("test-host", "testuser");

    let temp_dir = tempfile::tempdir().unwrap();
    let local_path = temp_dir.path().join("nonexistent.txt");

    let result = mock.copy_from("/remote/nonexistent.txt", &local_path).await;

    assert!(result.is_err());
    match result.unwrap_err() {
        RemoteExecError::FileCopyFailed { source_path, .. } => {
            assert_eq!(source_path, "/remote/nonexistent.txt");
        }
        err => panic!("Expected FileCopyFailed, got: {:?}", err),
    }
}

/// Test scripting multiple responses at once.
#[tokio::test]
async fn test_mock_script_multiple_responses() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");

    mock.script_responses([
        ("cmd1", ScriptedResponse::success("output1")),
        ("cmd2", ScriptedResponse::success("output2")),
        ("cmd3", ScriptedResponse::failure(1, "error3")),
    ]);

    let output1 = mock.exec("cmd1", Duration::from_secs(30)).await.unwrap();
    assert_eq!(output1.stdout, "output1");

    let output2 = mock.exec("cmd2", Duration::from_secs(30)).await.unwrap();
    assert_eq!(output2.stdout, "output2");

    let output3 = mock.exec("cmd3", Duration::from_secs(30)).await.unwrap();
    assert!(!output3.is_success());
    assert_eq!(output3.stderr, "error3");
}

/// Test response with custom duration.
#[tokio::test]
async fn test_mock_response_with_duration() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        "timed_cmd",
        ScriptedResponse::success("output").with_duration(Duration::from_millis(500)),
    );

    let output = mock.exec("timed_cmd", Duration::from_secs(30)).await.unwrap();

    assert_eq!(output.duration, Duration::from_millis(500));
}

/// Test response with stderr.
#[tokio::test]
async fn test_mock_response_with_stderr() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        "warning_cmd",
        ScriptedResponse::success_with_stderr("output", "warning: something happened"),
    );

    let output = mock.exec("warning_cmd", Duration::from_secs(30)).await.unwrap();

    assert!(output.is_success());
    assert_eq!(output.stdout, "output");
    assert_eq!(output.stderr, "warning: something happened");
}

/// Test mock cloning shares state.
#[tokio::test]
async fn test_mock_clone_shares_state() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response("cmd", ScriptedResponse::success("output"));

    let mock_clone = mock.clone();

    // Execute on original.
    mock.exec("cmd", Duration::from_secs(30)).await.unwrap();

    // Recorded commands should be visible on clone.
    assert!(mock_clone.was_executed("cmd"));
    assert_eq!(mock_clone.execution_count("cmd"), 1);
}

/// Verify max attempts boundary is respected for transient errors.
#[tokio::test]
async fn test_mock_transient_max_attempts_boundary() {
    let mut mock = MockRemoteExecutor::new("test-host", "testuser");
    mock.script_response(
        "boundary_cmd",
        ScriptedResponse::transient_then(
            5, // Fail 5 times
            "transient error",
            ScriptedResponse::success("finally!"),
        ),
    );

    // Execute 5 times - all should fail with transient error.
    for i in 1..=5 {
        let result = mock.exec("boundary_cmd", Duration::from_secs(30)).await;
        assert!(result.is_err(), "Attempt {} should have failed", i);
        assert!(
            result.unwrap_err().is_transient(),
            "Attempt {} should be transient",
            i
        );
    }

    // 6th attempt should succeed.
    let result = mock.exec("boundary_cmd", Duration::from_secs(30)).await;
    assert!(result.is_ok(), "Attempt 6 should have succeeded");
    assert_eq!(result.unwrap().stdout, "finally!");
}
