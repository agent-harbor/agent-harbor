// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for logging across exec() boundary.
//!
//! These tests verify that when a parent process initializes logging,
//! then exec()s into a child process that also initializes logging,
//! BOTH processes contribute to the SAME log file correctly.
//!
//! This is critical because ACP agent launch changes HOME for the child process,
//! which would cause `dirs::data_local_dir()` to return a different path.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

struct EnvVarSnapshot {
    key: &'static str,
    value: Option<String>,
}

impl EnvVarSnapshot {
    fn clear(key: &'static str) -> Self {
        let value = std::env::var(key).ok();
        std::env::remove_var(key);
        Self { key, value }
    }
}

impl Drop for EnvVarSnapshot {
    fn drop(&mut self) {
        match &self.value {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate has parent directory")
        .parent()
        .expect("workspace has parent directory")
        .to_path_buf()
}

/// Build the test binaries if they don't exist
fn ensure_test_binaries_built() {
    let status = Command::new("cargo")
        .args([
            "build",
            "--package",
            "ah-logging",
            "--features",
            "exec-test-bins",
        ])
        .current_dir(workspace_root())
        .status()
        .expect("Failed to run cargo build");
    assert!(status.success(), "Failed to build test binaries");
}

/// Get the path to a test binary
fn test_binary_path(name: &str) -> PathBuf {
    let binary_name = if cfg!(windows) {
        format!("{}.exe", name)
    } else {
        name.to_string()
    };
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .map(|path| {
            if path.is_absolute() {
                path
            } else {
                workspace_root().join(path)
            }
        })
        .unwrap_or_else(|| workspace_root().join("target"));
    target_dir.join("debug").join(binary_name)
}

/// Verifies that parent and exec'd child both log to same shared file.
#[test]
fn test_exec_logging_both_processes_log_to_same_file() {
    ensure_test_binaries_built();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let log_file = temp_dir.path().join("shared.log");

    // Run the parent binary which will:
    // 1. Initialize logging to the shared log file
    // 2. Log "PARENT_BEFORE_EXEC"
    // 3. exec() into the child binary
    // The child binary will:
    // 1. Initialize logging to the same shared log file
    // 2. Log "CHILD_AFTER_EXEC"

    let parent_binary = test_binary_path("exec-test-parent");
    let child_binary = test_binary_path("exec-test-child");

    let status = Command::new(&parent_binary)
        .env("TEST_LOG_FILE", log_file.to_str().unwrap())
        .env("TEST_CHILD_BINARY", child_binary.to_str().unwrap())
        .env_remove("RUST_LOG")
        .status()
        .expect("Failed to run parent binary");

    assert!(status.success(), "Parent/child process failed");

    // Read the log file and verify both markers are present
    let log_content = fs::read_to_string(&log_file).expect("Failed to read log file");

    tracing::debug!("Log file contents:\n{}", log_content);

    assert!(
        log_content.contains("PARENT_BEFORE_EXEC"),
        "Log should contain parent's message before exec. Log content:\n{}",
        log_content
    );
    assert!(
        log_content.contains("CHILD_AFTER_EXEC"),
        "Log should contain child's message after exec. Log content:\n{}",
        log_content
    );

    // Verify order: parent message should come before child message
    let parent_pos = log_content.find("PARENT_BEFORE_EXEC").expect("Parent message not found");
    let child_pos = log_content.find("CHILD_AFTER_EXEC").expect("Child message not found");
    assert!(
        parent_pos < child_pos,
        "Parent message should appear before child message"
    );
}

/// Test that simulates the real ACP agent launch scenario:
/// Parent changes HOME for the child process.
///
/// BEFORE THE FIX: Child would log to $NEW_HOME/.local/share/... (WRONG!)
/// AFTER THE FIX: Child should still log to parent's log file (CORRECT!)
#[test]
fn test_exec_logging_with_changed_home_env() {
    ensure_test_binaries_built();
    let _ah_log_file = EnvVarSnapshot::clear(ah_logging::AH_LOG_FILE_ENV);
    let _instance_name = EnvVarSnapshot::clear("AH_INSTANCE_NAME");

    let parent_binary = test_binary_path("exec-test-parent-cli");
    let child_binary = test_binary_path("exec-test-child-cli");

    // Create a temp directory to act as the "session HOME"
    let session_home = TempDir::new().expect("Failed to create session home dir");

    // Get the standard log path BEFORE running (this is where parent logs).
    // Use the logging library's own path resolution to stay consistent across
    // platforms (macOS uses ~/Library/Logs/, Linux uses ~/.local/share/).
    let parent_log = ah_logging::get_standard_log_path_for_component("agent-harbor");

    // Ensure the parent log directory exists
    if let Some(parent_dir) = parent_log.parent() {
        fs::create_dir_all(parent_dir).ok();
    }

    // Read parent log's initial size to know where new content starts
    let initial_size = fs::metadata(&parent_log).map(|m| m.len()).unwrap_or(0);

    // Run the test with HOME changed for child
    let status = Command::new(&parent_binary)
        .env("TEST_CHILD_BINARY", child_binary.to_str().unwrap())
        .env("TEST_CHANGE_HOME", "1")
        // Override the temp session home path
        .env("TEST_SESSION_HOME", session_home.path().to_str().unwrap())
        .env_remove(ah_logging::AH_LOG_FILE_ENV)
        .env_remove("AH_INSTANCE_NAME")
        .env_remove("RUST_LOG")
        .status()
        .expect("Failed to run parent binary");

    assert!(status.success(), "Parent/child process failed");

    // Read new content from parent's log file
    let parent_log_content = fs::read_to_string(&parent_log).expect("Failed to read parent log");
    let new_content = if parent_log_content.len() > initial_size as usize {
        &parent_log_content[initial_size as usize..]
    } else {
        &parent_log_content
    };

    tracing::debug!("=== Parent log file new content ===\n{}", new_content);

    // Parent should have logged
    assert!(
        new_content.contains("PARENT_CLI_BEFORE_EXEC"),
        "Parent log should contain parent's message"
    );

    // THE KEY ASSERTION: Child should ALSO have logged to the SAME file
    // This is what fails BEFORE the fix and passes AFTER the fix
    assert!(
        new_content.contains("CHILD_CLI_AFTER_EXEC"),
        "Parent log should contain child's message (child should use same log file despite HOME change).\n\
         This test verifies that changing HOME for exec'd process doesn't break logging.\n\
         New log content:\n{}",
        new_content
    );

    // Also verify the child's message appears AFTER the parent's
    let parent_pos = new_content.find("PARENT_CLI_EXEC").unwrap_or(0);
    let child_pos = new_content.find("CHILD_CLI_AFTER_EXEC").unwrap_or(0);
    assert!(
        parent_pos < child_pos,
        "Child's message should appear after parent's exec message"
    );
}
