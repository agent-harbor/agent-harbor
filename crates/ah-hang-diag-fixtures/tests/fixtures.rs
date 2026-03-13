// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for hang diagnosis fixtures.
//!
//! These tests verify that each fixture binary:
//! 1. Can be spawned successfully
//! 2. Sends the READY signal within a reasonable timeout
//! 3. Enters the expected blocked/progress state
//!
//! NOTE: These tests require the fixture binaries to be built first:
//! ```sh
//! cargo build -p ah-hang-diag-fixtures
//! ```

use ah_hang_diag_fixtures::{
    FixtureError, spawn_and_wait_ready, spawn_fixture, spawn_fixture_with_env, wait_for_ready,
};
use std::fs;
use std::io::Read;
use std::time::Duration;

/// Default timeout for waiting for the READY signal.
const READY_TIMEOUT: Duration = Duration::from_secs(5);

/// Timeout for progress fixtures that should complete.
const PROGRESS_TIMEOUT: Duration = Duration::from_secs(30);

// ============================================================================
// Helper Functions
// ============================================================================

/// Kills a child process and waits for it to terminate.
fn kill_and_wait(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Checks if a process is still running.
fn is_running(child: &mut std::process::Child) -> bool {
    matches!(child.try_wait(), Ok(None))
}

// ============================================================================
// hang_stdin_block Tests
// ============================================================================

#[test]
fn test_hang_stdin_block_spawns() {
    let result = spawn_fixture("hang_stdin_block");
    match result {
        Ok(mut child) => {
            kill_and_wait(&mut child);
        }
        // Skip if binary not built
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

#[test]
fn test_hang_stdin_block_sends_ready() {
    let result = spawn_and_wait_ready("hang_stdin_block", READY_TIMEOUT);
    match result {
        Ok(mut child) => {
            // Verify the process is still running (blocked on stdin)
            assert!(is_running(&mut child), "Process should be blocked on stdin");
            kill_and_wait(&mut child);
        }
        // Skip if binary not built
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

// ============================================================================
// hang_deadlock Tests
// ============================================================================

#[test]
fn test_hang_deadlock_spawns() {
    let result = spawn_fixture("hang_deadlock");
    match result {
        Ok(mut child) => {
            kill_and_wait(&mut child);
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

#[test]
fn test_hang_deadlock_sends_ready() {
    let result = spawn_and_wait_ready("hang_deadlock", READY_TIMEOUT);
    match result {
        Ok(mut child) => {
            // Verify the process is still running (in deadlock)
            assert!(is_running(&mut child), "Process should be in deadlock");
            kill_and_wait(&mut child);
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

// ============================================================================
// hang_busyloop_cpu Tests
// ============================================================================

#[test]
fn test_hang_busyloop_cpu_spawns() {
    let result = spawn_fixture("hang_busyloop_cpu");
    match result {
        Ok(mut child) => {
            kill_and_wait(&mut child);
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

#[test]
fn test_hang_busyloop_cpu_sends_ready() {
    let result = spawn_and_wait_ready("hang_busyloop_cpu", READY_TIMEOUT);
    match result {
        Ok(mut child) => {
            // Verify the process is still running (in busy loop)
            assert!(is_running(&mut child), "Process should be in busy loop");
            kill_and_wait(&mut child);
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

// ============================================================================
// hang_busyloop_sleep Tests
// ============================================================================

#[test]
fn test_hang_busyloop_sleep_spawns() {
    let result = spawn_fixture("hang_busyloop_sleep");
    match result {
        Ok(mut child) => {
            kill_and_wait(&mut child);
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

#[test]
fn test_hang_busyloop_sleep_sends_ready() {
    let result = spawn_and_wait_ready("hang_busyloop_sleep", READY_TIMEOUT);
    match result {
        Ok(mut child) => {
            // Verify the process is still running (in polling loop)
            assert!(is_running(&mut child), "Process should be in polling loop");
            kill_and_wait(&mut child);
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

// ============================================================================
// hang_network_connect Tests
// ============================================================================

#[test]
fn test_hang_network_connect_spawns() {
    let result = spawn_fixture("hang_network_connect");
    match result {
        Ok(mut child) => {
            kill_and_wait(&mut child);
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

#[test]
fn test_hang_network_connect_sends_ready() {
    let result = spawn_and_wait_ready("hang_network_connect", READY_TIMEOUT);
    match result {
        Ok(mut child) => {
            // Verify the process is still running (blocked on connect)
            // Note: The process might have already entered the blocked state
            // after sending READY, so it should still be running
            assert!(
                is_running(&mut child),
                "Process should be blocked on network connect"
            );
            kill_and_wait(&mut child);
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

// ============================================================================
// hang_network_recv Tests
// ============================================================================

#[test]
fn test_hang_network_recv_spawns() {
    let result = spawn_fixture("hang_network_recv");
    match result {
        Ok(mut child) => {
            kill_and_wait(&mut child);
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

#[test]
fn test_hang_network_recv_sends_ready() {
    let result = spawn_and_wait_ready("hang_network_recv", READY_TIMEOUT);
    match result {
        Ok(mut child) => {
            // Verify the process is still running (blocked on recv)
            assert!(
                is_running(&mut child),
                "Process should be blocked on network recv"
            );
            kill_and_wait(&mut child);
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

// ============================================================================
// hang_pipe_read Tests
// ============================================================================

#[test]
fn test_hang_pipe_read_spawns() {
    let result = spawn_fixture("hang_pipe_read");
    match result {
        Ok(mut child) => {
            kill_and_wait(&mut child);
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

#[test]
#[cfg(unix)]
fn test_hang_pipe_read_sends_ready() {
    let result = spawn_and_wait_ready("hang_pipe_read", READY_TIMEOUT);
    match result {
        Ok(mut child) => {
            // Verify the process is still running (blocked on pipe read)
            assert!(
                is_running(&mut child),
                "Process should be blocked on pipe read"
            );
            kill_and_wait(&mut child);
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

// ============================================================================
// hang_futex_wait Tests
// ============================================================================

#[test]
fn test_hang_futex_wait_spawns() {
    let result = spawn_fixture("hang_futex_wait");
    match result {
        Ok(mut child) => {
            kill_and_wait(&mut child);
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

#[test]
#[cfg(target_os = "linux")]
fn test_hang_futex_wait_sends_ready() {
    let result = spawn_and_wait_ready("hang_futex_wait", READY_TIMEOUT);
    match result {
        Ok(mut child) => {
            // Verify the process is still running (blocked on futex)
            assert!(
                is_running(&mut child),
                "Process should be blocked on futex wait"
            );
            kill_and_wait(&mut child);
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

// On non-Linux platforms, futex fixture exits immediately after ready
#[test]
#[cfg(not(target_os = "linux"))]
fn test_hang_futex_wait_sends_ready_non_linux() {
    let result = spawn_and_wait_ready("hang_futex_wait", READY_TIMEOUT);
    match result {
        Ok(mut child) => {
            // On non-Linux, the fixture exits after signaling ready
            // Wait for it to complete
            let status = child.wait();
            assert!(status.is_ok(), "Process should exit cleanly");
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        // On non-Linux, the process may exit before we read the ready signal,
        // which could cause an UnexpectedExit error - this is acceptable
        Err(FixtureError::UnexpectedExit { exit_code, .. }) => {
            // Exit code 0 means it exited cleanly as expected
            assert_eq!(exit_code, Some(0), "Should exit with code 0 on non-Linux");
        }
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

// ============================================================================
// progress_compile Tests
// ============================================================================

#[test]
fn test_progress_compile_spawns() {
    let result = spawn_fixture("progress_compile");
    match result {
        Ok(mut child) => {
            kill_and_wait(&mut child);
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

#[test]
fn test_progress_compile_completes() {
    let result = spawn_and_wait_ready("progress_compile", READY_TIMEOUT);
    match result {
        Ok(mut child) => {
            // Wait for the process to complete (it should finish compilation)
            let status = match child.wait_timeout(PROGRESS_TIMEOUT) {
                Ok(Some(s)) => s,
                Ok(None) => {
                    kill_and_wait(&mut child);
                    panic!("progress_compile should complete within timeout");
                }
                Err(e) => {
                    kill_and_wait(&mut child);
                    panic!("Error waiting for progress_compile: {e}");
                }
            };

            assert!(
                status.success(),
                "progress_compile should exit successfully"
            );
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

// ============================================================================
// progress_download Tests
// ============================================================================

#[test]
fn test_progress_download_spawns() {
    let result = spawn_fixture("progress_download");
    match result {
        Ok(mut child) => {
            kill_and_wait(&mut child);
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

#[test]
fn test_progress_download_completes() {
    let result = spawn_and_wait_ready("progress_download", READY_TIMEOUT);
    match result {
        Ok(mut child) => {
            // Wait for the process to complete (it should finish download)
            let status = match child.wait_timeout(PROGRESS_TIMEOUT) {
                Ok(Some(s)) => s,
                Ok(None) => {
                    kill_and_wait(&mut child);
                    panic!("progress_download should complete within timeout");
                }
                Err(e) => {
                    kill_and_wait(&mut child);
                    panic!("Error waiting for progress_download: {e}");
                }
            };

            assert!(
                status.success(),
                "progress_download should exit successfully"
            );
        }
        Err(FixtureError::BinaryNotFound { .. }) => (),
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

// ============================================================================
// READY_FILE Environment Variable Tests
// ============================================================================

/// Tests that the READY_FILE environment variable works correctly.
///
/// This test uses `spawn_fixture_with_env` to pass the environment variable
/// directly to the child process, avoiding thread-safety issues with
/// `env::set_var` when tests run in parallel.
#[test]
fn test_ready_file_env_var() {
    let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
    let ready_file = temp_dir.path().join("ready_signal");

    // Spawn fixture with READY_FILE environment variable set explicitly
    // This is thread-safe unlike env::set_var
    let result = spawn_fixture_with_env(
        "hang_stdin_block",
        [(ah_hang_diag_fixtures::READY_FILE_ENV, &ready_file)],
    );

    match result {
        Ok(mut child) => {
            // Wait for ready
            if wait_for_ready(&mut child, READY_TIMEOUT).is_ok() {
                // Give filesystem a moment to sync under heavy load.
                // The fixture writes to stdout first (which we've received),
                // then writes the file. Under heavy parallel test load,
                // the file may not be immediately visible.
                std::thread::sleep(Duration::from_millis(50));

                // Check that the ready file was created
                assert!(
                    ready_file.exists(),
                    "READY_FILE should be created by fixture"
                );

                // Check file contents
                let mut contents = String::new();
                if let Ok(mut file) = fs::File::open(&ready_file) {
                    let _ = file.read_to_string(&mut contents);
                }
                assert_eq!(
                    contents.trim(),
                    "READY",
                    "READY_FILE should contain 'READY'"
                );
            }

            kill_and_wait(&mut child);
        }
        Err(FixtureError::BinaryNotFound { .. }) => {
            // Skip if binary not built
        }
        Err(e) => panic!("Unexpected error: {e}"),
    }
}

/// Extension trait to add wait_timeout to Child.
/// This is a workaround since std::process::Child doesn't have wait_timeout.
trait ChildExt {
    fn wait_timeout(
        &mut self,
        timeout: Duration,
    ) -> std::io::Result<Option<std::process::ExitStatus>>;
}

impl ChildExt for std::process::Child {
    fn wait_timeout(
        &mut self,
        timeout: Duration,
    ) -> std::io::Result<Option<std::process::ExitStatus>> {
        use std::time::Instant;

        let start = Instant::now();
        let poll_interval = Duration::from_millis(50);

        while start.elapsed() < timeout {
            if let Some(status) = self.try_wait()? {
                return Ok(Some(status));
            }
            std::thread::sleep(poll_interval);
        }

        Ok(None)
    }
}
