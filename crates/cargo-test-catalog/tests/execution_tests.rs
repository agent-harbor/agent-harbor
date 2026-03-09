// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the external test execution module.
//!
//! These tests verify that the execution module correctly:
//! - Spawns processes with the specified command and arguments
//! - Applies working directory and environment variables
//! - Enforces timeouts with process termination
//! - Maps exit codes to pass/fail status
//! - Captures stdout and stderr for failure reporting
//!
//! # Test Organization
//!
//! Tests are organized by functionality:
//! - Basic execution: `test_execute_simple_command`, `test_execute_with_args`
//! - Working directory: `test_execute_applies_cwd`
//! - Environment: `test_execute_applies_env`
//! - Timeout: `test_execute_timeout_kills_process`
//! - Exit codes: `test_execute_nonzero_exit_fails`
//!
//! # Note on Platform Specificity
//!
//! Some tests rely on Unix commands like `echo`, `pwd`, `sleep`, and `sh`.
//! These tests are conditionally compiled to run only on Unix platforms.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use cargo_test_catalog::execution::{
    ExecutionConfig, ExecutionError, ExecutionErrorKind, ExecutionResult, execute_test,
};
use cargo_test_catalog::yaml::ExternalTestDefinition;

// ============================================================================
// Helper functions
// ============================================================================

/// Create a test definition with common defaults
fn test_def(id: &str, command: &str) -> ExternalTestDefinition {
    ExternalTestDefinition {
        id: id.to_string(),
        description: format!("Test: {}", id),
        command: command.to_string(),
        ..Default::default()
    }
}

/// Create a test definition with arguments
fn test_def_with_args(id: &str, command: &str, args: Vec<&str>) -> ExternalTestDefinition {
    let mut def = test_def(id, command);
    def.args = args.into_iter().map(String::from).collect();
    def
}

// ============================================================================
// Basic Execution Tests
// ============================================================================

/// Test that a simple echo command executes successfully.
///
/// This is the most basic test - it verifies that we can:
/// - Spawn a process
/// - Wait for it to complete
/// - Capture stdout
/// - Report success
#[test]
fn test_execute_simple_command() {
    let test = test_def("simple_echo", "echo");
    let test = ExternalTestDefinition {
        args: vec!["hello".to_string()],
        ..test
    };

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let result = execute_test(&config).expect("execution should succeed");

    assert!(result.success, "test should pass: {:?}", result);
    assert_eq!(result.exit_code, Some(0), "exit code should be 0");
    assert_eq!(result.stdout.trim(), "hello", "stdout should be 'hello'");
    assert!(result.stderr.is_empty(), "stderr should be empty");
    assert!(!result.timed_out, "should not timeout");
}

/// Test that multiple arguments are passed correctly to the command.
///
/// Verifies that the `args` field is correctly applied to the spawned process.
#[test]
fn test_execute_with_args() {
    let test = test_def_with_args("echo_args", "echo", vec!["one", "two", "three"]);

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let result = execute_test(&config).expect("execution should succeed");

    assert!(result.success, "test should pass");
    assert_eq!(
        result.stdout.trim(),
        "one two three",
        "stdout should contain all arguments"
    );
}

/// Test that arguments with special characters are handled correctly.
///
/// This tests that arguments are passed as-is without shell interpretation.
/// Uses the `print-args` helper binary (a Rust binary in this crate) instead of
/// `printf`, because the system `printf` on Windows (Git for Windows) does not
/// support format-string recycling or `\n` escape sequences the same way as
/// the Unix coreutils `printf`.
#[test]
fn test_execute_with_special_chars_in_args() {
    // Use print-args helper binary which prints each argument on its own line.
    // This is cross-platform (Linux, macOS, Windows) unlike printf.
    let print_args_bin = assert_cmd::cargo::cargo_bin!("print-args");
    let test = test_def_with_args(
        "special_chars",
        print_args_bin.to_str().expect("binary path should be valid UTF-8"),
        vec!["hello world", "$HOME", "foo*bar"],
    );

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let result = execute_test(&config).expect("execution should succeed");

    assert!(result.success, "test should pass");
    // print-args prints each argument on its own line
    let lines: Vec<&str> = result.stdout.trim().lines().collect();
    assert_eq!(lines, vec!["hello world", "$HOME", "foo*bar"]);
}

// ============================================================================
// Working Directory Tests
// ============================================================================

/// Test that the working directory is applied from test.cwd.
///
/// Verifies that when `cwd` is specified in the test definition,
/// the process is executed in that directory.
#[test]
fn test_execute_applies_cwd() {
    let test = ExternalTestDefinition {
        id: "cwd_test".to_string(),
        description: "Test cwd application".to_string(),
        command: "pwd".to_string(),
        cwd: Some("/tmp".to_string()),
        ..Default::default()
    };

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let result = execute_test(&config).expect("execution should succeed");

    assert!(result.success, "test should pass");
    let output = result.stdout.trim();
    // On some systems /tmp is a symlink (e.g., to /private/tmp on macOS)
    assert!(
        output == "/tmp" || output.ends_with("/tmp") || output.contains("tmp"),
        "expected pwd to show /tmp or similar, got: {}",
        output
    );
}

/// Test that cwd_override takes precedence over test.cwd.
///
/// This verifies the override mechanism works correctly.
#[test]
fn test_execute_cwd_override_takes_precedence() {
    let test = ExternalTestDefinition {
        id: "cwd_override_test".to_string(),
        description: "Test cwd override".to_string(),
        command: "pwd".to_string(),
        cwd: Some("/var".to_string()), // This should be ignored
        ..Default::default()
    };

    let config = ExecutionConfig {
        test,
        cwd_override: Some(PathBuf::from("/tmp")), // This should be used
    };

    let result = execute_test(&config).expect("execution should succeed");

    assert!(result.success, "test should pass");
    let output = result.stdout.trim();
    // Should be /tmp, not /var
    assert!(
        output == "/tmp" || output.ends_with("/tmp") || output.contains("tmp"),
        "expected pwd to show /tmp (override), not /var, got: {}",
        output
    );
    assert!(
        !output.ends_with("/var") && output != "/var",
        "should not be /var (the test.cwd value)"
    );
}

/// Test that invalid working directory is properly reported as error.
#[test]
fn test_execute_invalid_cwd_returns_error() {
    let test = ExternalTestDefinition {
        id: "invalid_cwd".to_string(),
        description: "Test invalid cwd".to_string(),
        command: "echo".to_string(),
        cwd: Some("/nonexistent/directory/xyz123".to_string()),
        ..Default::default()
    };

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let result = execute_test(&config);

    assert!(result.is_err(), "should return error for invalid cwd");
    let err = result.unwrap_err();
    assert_eq!(
        err.kind,
        ExecutionErrorKind::InvalidWorkingDirectory,
        "error kind should be InvalidWorkingDirectory"
    );
}

// ============================================================================
// Environment Variable Tests
// ============================================================================

/// Test that environment variables are applied to the process.
///
/// Verifies that the `env` map from the test definition is passed
/// to the spawned process.
#[test]
fn test_execute_applies_env() {
    let mut env = HashMap::new();
    env.insert(
        "TEST_VAR_UNIQUE_12345".to_string(),
        "expected_value".to_string(),
    );

    let test = ExternalTestDefinition {
        id: "env_test".to_string(),
        description: "Test environment variables".to_string(),
        command: "sh".to_string(),
        args: vec!["-c".to_string(), "echo $TEST_VAR_UNIQUE_12345".to_string()],
        env,
        ..Default::default()
    };

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let result = execute_test(&config).expect("execution should succeed");

    assert!(result.success, "test should pass");
    assert_eq!(
        result.stdout.trim(),
        "expected_value",
        "env var should be set"
    );
}

/// Test that multiple environment variables are all applied.
#[test]
fn test_execute_applies_multiple_env() {
    let mut env = HashMap::new();
    env.insert("VAR_A".to_string(), "value_a".to_string());
    env.insert("VAR_B".to_string(), "value_b".to_string());
    env.insert("VAR_C".to_string(), "value_c".to_string());

    let test = ExternalTestDefinition {
        id: "multi_env_test".to_string(),
        description: "Test multiple env vars".to_string(),
        command: "sh".to_string(),
        args: vec!["-c".to_string(), "echo $VAR_A-$VAR_B-$VAR_C".to_string()],
        env,
        ..Default::default()
    };

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let result = execute_test(&config).expect("execution should succeed");

    assert!(result.success, "test should pass");
    assert_eq!(result.stdout.trim(), "value_a-value_b-value_c");
}

/// Test that environment variables can override inherited values.
#[test]
fn test_execute_env_overrides_inherited() {
    // PATH is typically inherited - we'll override it with a custom value
    // and verify the override works by checking it in the script
    let mut env = HashMap::new();
    env.insert(
        "TEST_OVERRIDE_VAR".to_string(),
        "overridden_value".to_string(),
    );

    // Set this in our environment first, then override in the test
    std::env::set_var("TEST_OVERRIDE_VAR", "original_value");

    let test = ExternalTestDefinition {
        id: "env_override_test".to_string(),
        description: "Test env override".to_string(),
        command: "sh".to_string(),
        args: vec!["-c".to_string(), "echo $TEST_OVERRIDE_VAR".to_string()],
        env,
        ..Default::default()
    };

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let result = execute_test(&config).expect("execution should succeed");

    // Clean up
    std::env::remove_var("TEST_OVERRIDE_VAR");

    assert!(result.success, "test should pass");
    assert_eq!(
        result.stdout.trim(),
        "overridden_value",
        "env var should be overridden"
    );
}

// ============================================================================
// Timeout Tests
// ============================================================================

/// Test that timeout kills long-running processes.
///
/// This is a critical test - it verifies that:
/// 1. The timeout is enforced
/// 2. The process is actually killed
/// 3. The result correctly indicates timeout
#[test]
fn test_execute_timeout_kills_process() {
    let test = ExternalTestDefinition {
        id: "timeout_test".to_string(),
        description: "Test timeout enforcement".to_string(),
        command: "sleep".to_string(),
        args: vec!["60".to_string()],    // Sleep for 60 seconds
        timeout: Some("1s".to_string()), // But timeout after 1 second
        ..Default::default()
    };

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let start = Instant::now();
    let result = execute_test(&config).expect("execution should succeed (timeout is not an error)");
    let elapsed = start.elapsed();

    // Verify timeout behavior
    assert!(!result.success, "test should fail due to timeout");
    assert!(result.timed_out, "should be marked as timed out");

    // Verify timing - should complete in ~1-2 seconds, not 60
    assert!(
        elapsed < Duration::from_secs(10),
        "should timeout quickly (took {:?})",
        elapsed
    );

    // Exit code should be None (killed by signal) or possibly platform-specific
    // The important thing is that success is false and timed_out is true
}

/// Test that the default timeout is applied when none is specified.
///
/// This test uses a short-running command and verifies it completes
/// without timing out, demonstrating the default timeout is generous.
#[test]
fn test_execute_default_timeout_is_generous() {
    let test = ExternalTestDefinition {
        id: "no_timeout_specified".to_string(),
        description: "Test default timeout".to_string(),
        command: "sleep".to_string(),
        args: vec!["0.1".to_string()], // 100ms
        timeout: None,                 // No timeout specified
        ..Default::default()
    };

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let result = execute_test(&config).expect("execution should succeed");

    assert!(result.success, "test should pass");
    assert!(!result.timed_out, "should not timeout with default timeout");
}

// ============================================================================
// Exit Code Tests
// ============================================================================

/// Test that nonzero exit code results in failure.
///
/// This verifies the default expected_exit of 0 is used.
#[test]
fn test_execute_nonzero_exit_fails() {
    let test = ExternalTestDefinition {
        id: "nonzero_exit".to_string(),
        description: "Test nonzero exit detection".to_string(),
        command: "false".to_string(), // 'false' always exits with 1
        expected_exit: Some(0),       // Default - expect 0
        ..Default::default()
    };

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let result = execute_test(&config).expect("execution should succeed");

    assert!(!result.success, "test should fail (nonzero exit)");
    assert_eq!(result.exit_code, Some(1), "exit code should be 1");
    assert!(!result.timed_out, "should not have timed out");
}

/// Test that expected nonzero exit code is correctly recognized as success.
///
/// This verifies that the expected_exit field works correctly.
#[test]
fn test_execute_expected_nonzero_exit_passes() {
    let test = ExternalTestDefinition {
        id: "expected_nonzero".to_string(),
        description: "Test expected nonzero exit".to_string(),
        command: "false".to_string(), // 'false' always exits with 1
        expected_exit: Some(1),       // We expect 1
        ..Default::default()
    };

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let result = execute_test(&config).expect("execution should succeed");

    assert!(
        result.success,
        "test should pass (exit matches expected): {:?}",
        result
    );
    assert_eq!(result.exit_code, Some(1));
}

/// Test that specific exit codes are captured correctly.
#[test]
fn test_execute_captures_specific_exit_codes() {
    // Use sh -c to exit with a specific code
    for expected_code in [0, 1, 2, 42, 127, 255] {
        let test = ExternalTestDefinition {
            id: format!("exit_{}", expected_code),
            description: format!("Test exit code {}", expected_code),
            command: "sh".to_string(),
            args: vec!["-c".to_string(), format!("exit {}", expected_code)],
            expected_exit: Some(expected_code),
            ..Default::default()
        };

        let config = ExecutionConfig {
            test,
            cwd_override: None,
        };

        let result = execute_test(&config).expect("execution should succeed");

        assert!(
            result.success,
            "test should pass for exit code {}",
            expected_code
        );
        assert_eq!(
            result.exit_code,
            Some(expected_code),
            "exit code should match"
        );
    }
}

// ============================================================================
// Output Capture Tests
// ============================================================================

/// Test that stdout is captured correctly.
#[test]
fn test_execute_captures_stdout() {
    let test = ExternalTestDefinition {
        id: "stdout_capture".to_string(),
        description: "Test stdout capture".to_string(),
        command: "echo".to_string(),
        args: vec!["stdout content here".to_string()],
        ..Default::default()
    };

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let result = execute_test(&config).expect("execution should succeed");

    assert!(result.success);
    assert_eq!(result.stdout.trim(), "stdout content here");
}

/// Test that stderr is captured correctly.
#[test]
fn test_execute_captures_stderr() {
    let test = ExternalTestDefinition {
        id: "stderr_capture".to_string(),
        description: "Test stderr capture".to_string(),
        command: "sh".to_string(),
        args: vec!["-c".to_string(), "echo stderr content >&2".to_string()],
        ..Default::default()
    };

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let result = execute_test(&config).expect("execution should succeed");

    assert!(result.success);
    assert_eq!(result.stderr.trim(), "stderr content");
}

/// Test that both stdout and stderr are captured independently.
#[test]
fn test_execute_captures_both_streams() {
    let test = ExternalTestDefinition {
        id: "both_streams".to_string(),
        description: "Test both streams".to_string(),
        command: "sh".to_string(),
        args: vec![
            "-c".to_string(),
            "echo to_stdout; echo to_stderr >&2".to_string(),
        ],
        ..Default::default()
    };

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let result = execute_test(&config).expect("execution should succeed");

    assert!(result.success);
    assert_eq!(result.stdout.trim(), "to_stdout");
    assert_eq!(result.stderr.trim(), "to_stderr");
}

/// Test that multiline output is captured correctly.
#[test]
fn test_execute_captures_multiline_output() {
    let test = ExternalTestDefinition {
        id: "multiline".to_string(),
        description: "Test multiline output".to_string(),
        command: "sh".to_string(),
        args: vec![
            "-c".to_string(),
            "echo line1; echo line2; echo line3".to_string(),
        ],
        ..Default::default()
    };

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let result = execute_test(&config).expect("execution should succeed");

    assert!(result.success);
    let lines: Vec<&str> = result.stdout.trim().lines().collect();
    assert_eq!(lines, vec!["line1", "line2", "line3"]);
}

// ============================================================================
// Error Handling Tests
// ============================================================================

/// Test that command not found returns appropriate error.
#[test]
fn test_execute_command_not_found() {
    let test = ExternalTestDefinition {
        id: "not_found".to_string(),
        description: "Test command not found".to_string(),
        command: "/this/command/does/not/exist/12345".to_string(),
        ..Default::default()
    };

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let result = execute_test(&config);

    assert!(result.is_err(), "should return error");
    let err = result.unwrap_err();
    assert_eq!(err.kind, ExecutionErrorKind::CommandNotFound);
    assert!(err.message.contains("command not found"));
}

/// Test that error formatting is correct.
#[test]
fn test_execution_error_display() {
    let err = ExecutionError::command_not_found(
        "nonexistent",
        std::io::Error::new(std::io::ErrorKind::NotFound, "not found"),
    );

    let msg = err.to_string();
    assert!(msg.contains("command not found"));
    assert!(msg.contains("nonexistent"));
}

// ============================================================================
// Duration Tests
// ============================================================================

/// Test that duration is recorded accurately.
#[test]
fn test_execute_records_duration() {
    let test = ExternalTestDefinition {
        id: "duration_test".to_string(),
        description: "Test duration recording".to_string(),
        command: "sleep".to_string(),
        args: vec!["0.2".to_string()], // 200ms
        ..Default::default()
    };

    let config = ExecutionConfig {
        test,
        cwd_override: None,
    };

    let result = execute_test(&config).expect("execution should succeed");

    assert!(result.success);
    // Duration should be at least 200ms but not too much more
    assert!(
        result.duration >= Duration::from_millis(150),
        "duration should be at least ~200ms: {:?}",
        result.duration
    );
    assert!(
        result.duration < Duration::from_secs(2),
        "duration should not be too long: {:?}",
        result.duration
    );
}

// ============================================================================
// Result Formatting Tests
// ============================================================================

/// Test that failure results are formatted correctly.
#[test]
fn test_execution_result_format_failure() {
    let result = ExecutionResult {
        success: false,
        exit_code: Some(1),
        stdout: "some stdout".to_string(),
        stderr: "error message".to_string(),
        duration: Duration::from_secs(2),
        timed_out: false,
    };

    let formatted = result.format_failure();

    assert!(formatted.contains("Exit code: 1"));
    assert!(formatted.contains("some stdout"));
    assert!(formatted.contains("error message"));
    assert!(formatted.contains("stdout") || formatted.contains("stdout"));
    assert!(formatted.contains("stderr") || formatted.contains("stderr"));
}

/// Test that timeout failures are formatted correctly.
#[test]
fn test_execution_result_format_timeout() {
    let result = ExecutionResult {
        success: false,
        exit_code: None,
        stdout: "partial output".to_string(),
        stderr: "".to_string(),
        duration: Duration::from_secs(30),
        timed_out: true,
    };

    let formatted = result.format_failure();

    assert!(
        formatted.contains("TIMEOUT"),
        "should indicate timeout: {}",
        formatted
    );
    assert!(formatted.contains("partial output"));
}
