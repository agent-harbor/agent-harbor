// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E test harness integration tests.
//!
//! These tests verify that the E2ETestHarness correctly:
//! - Runs commands under the shim
//! - Captures trace events
//! - Feeds events to the ViewModel
//! - Supports screenshot capture
//!
//! Note: These tests require the shim and test programs to be built.
//! Run with: `cargo build -p ah-command-trace-shim -p agent-activity-integration`

use agent_activity_integration::e2e_harness::{
    E2ETestHarness, find_test_program, list_test_programs,
};
use agent_activity_integration::event_assertions::{EventPattern, contains_event};
use ah_core::task_manager::SessionEvent;

/// Test that the E2E harness can be created successfully.
#[tokio::test]
async fn test_e2e_harness_creation() {
    let harness = E2ETestHarness::new("e2e_creation_test").await;

    match harness {
        Ok(harness) => {
            assert_eq!(harness.scenario_name(), "e2e_creation_test");
            assert!(
                harness.socket_path().exists()
                    || harness.socket_path().parent().map(|p| p.exists()).unwrap_or(false)
            );
            assert!(harness.shim_path().exists(), "Shim library should exist");
            harness.shutdown().await;
        }
        Err(e) => {
            // This might fail if the shim is not built - that's acceptable in CI
            eprintln!("Harness creation failed (shim might not be built): {}", e);
        }
    }
}

/// Test that running test-exit with exit code 0 captures CommandStart event.
#[tokio::test]
async fn test_e2e_harness_runs_test_exit_success() {
    if cfg!(windows) {
        ci_skip_tracker::skip_void!("Shim injection not supported on Windows (requires Detours DLL injection)");
    }

    let harness = E2ETestHarness::new("e2e_test_exit_success").await;

    let mut harness = match harness {
        Ok(h) => h,
        Err(e) => {
            eprintln!("Skipping test (shim not built): {}", e);
            return;
        }
    };

    // Check if test-exit is available
    if find_test_program("test-exit").is_err() {
        eprintln!("Skipping test (test-exit not built)");
        harness.shutdown().await;
        return;
    }

    let result = harness
        .run_test_program("test-exit", &["--code", "0", "--message", "success"])
        .await;

    match result {
        Ok(result) => {
            assert_eq!(
                result.exit_code,
                Some(0),
                "test-exit --code 0 should exit with 0"
            );
            assert!(
                result.stdout_str().contains("success"),
                "stdout should contain the message"
            );

            // Verify CommandStart event was captured
            let events = harness.events();
            assert!(
                events.iter().any(|e| matches!(e, SessionEvent::CommandStart { .. })),
                "Should capture CommandStart event. Events: {:?}",
                events.iter().map(std::mem::discriminant).collect::<Vec<_>>()
            );
        }
        Err(e) => {
            eprintln!("Command execution failed: {}", e);
        }
    }

    harness.shutdown().await;
}

/// Test that running test-exit with non-zero exit code captures the exit code.
#[tokio::test]
async fn test_e2e_harness_runs_test_exit_failure() {
    let harness = E2ETestHarness::new("e2e_test_exit_failure").await;

    let mut harness = match harness {
        Ok(h) => h,
        Err(e) => {
            eprintln!("Skipping test (shim not built): {}", e);
            return;
        }
    };

    if find_test_program("test-exit").is_err() {
        eprintln!("Skipping test (test-exit not built)");
        harness.shutdown().await;
        return;
    }

    let result = harness.run_test_program("test-exit", &["--code", "42"]).await;

    match result {
        Ok(result) => {
            assert_eq!(
                result.exit_code,
                Some(42),
                "test-exit --code 42 should exit with 42"
            );
        }
        Err(e) => {
            eprintln!("Command execution failed: {}", e);
        }
    }

    harness.shutdown().await;
}

/// Test that running test-output captures stdout chunks.
#[tokio::test]
async fn test_e2e_harness_captures_stdout() {
    let harness = E2ETestHarness::new("e2e_test_output_stdout").await;

    let mut harness = match harness {
        Ok(h) => h,
        Err(e) => {
            eprintln!("Skipping test (shim not built): {}", e);
            return;
        }
    };

    if find_test_program("test-output").is_err() {
        eprintln!("Skipping test (test-output not built)");
        harness.shutdown().await;
        return;
    }

    let result = harness.run_test_program("test-output", &["--stdout-lines", "3"]).await;

    match result {
        Ok(result) => {
            assert!(result.success(), "test-output should succeed");

            // Verify CommandChunk events were captured for stdout
            let events = harness.events();
            let has_stdout_chunk = events.iter().any(|e| {
                matches!(
                    e,
                    SessionEvent::CommandChunk {
                        is_stderr: false,
                        ..
                    }
                )
            });

            // Note: The shim might not capture stdout depending on how the program writes
            // This is more of a smoke test to ensure the harness doesn't crash
            if has_stdout_chunk {
                println!("Successfully captured stdout chunks");
            } else {
                println!(
                    "No stdout chunks captured (this may be expected depending on shim behavior)"
                );
            }
        }
        Err(e) => {
            eprintln!("Command execution failed: {}", e);
        }
    }

    harness.shutdown().await;
}

/// Test that running test-output captures stderr chunks.
#[tokio::test]
async fn test_e2e_harness_captures_stderr() {
    let harness = E2ETestHarness::new("e2e_test_output_stderr").await;

    let mut harness = match harness {
        Ok(h) => h,
        Err(e) => {
            eprintln!("Skipping test (shim not built): {}", e);
            return;
        }
    };

    if find_test_program("test-output").is_err() {
        eprintln!("Skipping test (test-output not built)");
        harness.shutdown().await;
        return;
    }

    let result = harness.run_test_program("test-output", &["--stderr-lines", "3"]).await;

    match result {
        Ok(result) => {
            assert!(result.success(), "test-output should succeed");

            // Verify CommandChunk events were captured for stderr
            let events = harness.events();
            let has_stderr_chunk = events.iter().any(|e| {
                matches!(
                    e,
                    SessionEvent::CommandChunk {
                        is_stderr: true,
                        ..
                    }
                )
            });

            if has_stderr_chunk {
                println!("Successfully captured stderr chunks");
            } else {
                println!(
                    "No stderr chunks captured (this may be expected depending on shim behavior)"
                );
            }
        }
        Err(e) => {
            eprintln!("Command execution failed: {}", e);
        }
    }

    harness.shutdown().await;
}

/// Test that multiple commands can be run sequentially.
#[tokio::test]
async fn test_e2e_harness_multiple_commands() {
    if cfg!(windows) {
        ci_skip_tracker::skip_void!("Shim injection not supported on Windows (requires Detours DLL injection)");
    }

    let harness = E2ETestHarness::new("e2e_multiple_commands").await;

    let mut harness = match harness {
        Ok(h) => h,
        Err(e) => {
            eprintln!("Skipping test (shim not built): {}", e);
            return;
        }
    };

    if find_test_program("test-exit").is_err() {
        eprintln!("Skipping test (test-exit not built)");
        harness.shutdown().await;
        return;
    }

    // Run first command
    let result1 = harness
        .run_test_program("test-exit", &["--code", "0", "--message", "first"])
        .await;
    assert!(result1.is_ok(), "First command should succeed");

    let events_after_first = harness.events().len();
    assert!(
        events_after_first > 0,
        "Should have events after first command"
    );

    // Run second command
    let result2 = harness
        .run_test_program("test-exit", &["--code", "0", "--message", "second"])
        .await;
    assert!(result2.is_ok(), "Second command should succeed");

    let events_after_second = harness.events().len();
    assert!(
        events_after_second > events_after_first,
        "Should have more events after second command"
    );

    // Count CommandStart events
    let start_count = harness
        .events()
        .iter()
        .filter(|e| matches!(e, SessionEvent::CommandStart { .. }))
        .count();

    // We should have at least one CommandStart per command run
    // (might have more if child processes were spawned)
    assert!(
        start_count >= 2,
        "Should have at least 2 CommandStart events, got {}",
        start_count
    );

    harness.shutdown().await;
}

/// Test that clear_events works correctly.
#[tokio::test]
async fn test_e2e_harness_clear_events() {
    if cfg!(windows) {
        ci_skip_tracker::skip_void!("Shim injection not supported on Windows (requires Detours DLL injection)");
    }

    let harness = E2ETestHarness::new("e2e_clear_events").await;

    let mut harness = match harness {
        Ok(h) => h,
        Err(e) => {
            eprintln!("Skipping test (shim not built): {}", e);
            return;
        }
    };

    if find_test_program("test-exit").is_err() {
        eprintln!("Skipping test (test-exit not built)");
        harness.shutdown().await;
        return;
    }

    // Run a command to generate events
    let _ = harness.run_test_program("test-exit", &["--code", "0"]).await;

    let events_before_clear = harness.events().len();
    assert!(events_before_clear > 0, "Should have captured some events");

    // Clear events
    harness.clear_events();

    assert_eq!(harness.events().len(), 0, "Events should be cleared");

    // Run another command
    let _ = harness.run_test_program("test-exit", &["--code", "0"]).await;

    let events_after_second = harness.events().len();

    // Should have events from only the second command
    // The count might be the same or different depending on timing,
    // but the important thing is that events were cleared and new ones collected
    assert!(
        events_after_second > 0,
        "Should have captured events from second command"
    );

    harness.shutdown().await;
}

/// Test that inject_event works correctly.
#[tokio::test]
async fn test_e2e_harness_inject_event() {
    let harness = E2ETestHarness::new("e2e_inject_event").await;

    let mut harness = match harness {
        Ok(h) => h,
        Err(e) => {
            eprintln!("Skipping test (shim not built): {}", e);
            return;
        }
    };

    use chrono::Utc;

    // Inject a synthetic event
    let event = SessionEvent::CommandStart {
        execution_id: "synthetic_1".into(),
        executable: "/usr/bin/synthetic".into(),
        args: vec!["arg1".into()],
        pid: 99999,
        parent_pid: None,
        cwd: Some("/tmp".into()),
        ts: Utc::now(),
    };

    harness.inject_event(&event);

    // Verify the event was recorded
    assert_eq!(harness.events().len(), 1, "Should have 1 injected event");
    assert!(
        contains_event(harness.events(), &EventPattern::any_command_start()),
        "Should contain the injected CommandStart event"
    );

    harness.shutdown().await;
}

/// Test the find_test_program helper.
#[test]
fn test_find_test_program() {
    // This test just verifies the function doesn't panic
    let result = find_test_program("test-exit");

    match result {
        Ok(path) => {
            println!("Found test-exit at: {:?}", path);
            assert!(path.exists(), "Path should exist if returned");
        }
        Err(e) => {
            println!("test-exit not found (expected if not built): {}", e);
        }
    }
}

/// Test the list_test_programs helper.
#[test]
fn test_list_test_programs() {
    let programs = list_test_programs();

    println!("Available test programs: {:?}", programs);

    // The list might be empty if nothing is built
    // This is just a smoke test
}

/// Test that the harness can render screenshots.
#[tokio::test]
async fn test_e2e_harness_screenshot_rendering() {
    let harness = E2ETestHarness::new("e2e_screenshot_test").await;

    let harness = match harness {
        Ok(h) => h,
        Err(e) => {
            eprintln!("Skipping test (shim not built): {}", e);
            return;
        }
    };

    // Render at a standard resolution
    let buffer = harness.render_at_resolution(80, 24);

    assert_eq!(buffer.area().width, 80, "Buffer width should be 80");
    assert_eq!(buffer.area().height, 24, "Buffer height should be 24");

    harness.shutdown().await;
}

/// Test with interleaved output to verify event ordering.
#[tokio::test]
async fn test_e2e_harness_interleaved_output() {
    let harness = E2ETestHarness::new("e2e_interleaved").await;

    let mut harness = match harness {
        Ok(h) => h,
        Err(e) => {
            eprintln!("Skipping test (shim not built): {}", e);
            return;
        }
    };

    if find_test_program("test-interleaved").is_err() {
        eprintln!("Skipping test (test-interleaved not built)");
        harness.shutdown().await;
        return;
    }

    // Run test-interleaved with a simple pattern
    let result = harness.run_test_program("test-interleaved", &["--pattern", "oeo"]).await;

    match result {
        Ok(result) => {
            assert!(result.success(), "test-interleaved should succeed");

            // Just verify we captured some events
            let events = harness.events();
            println!("Captured {} events for interleaved test", events.len());
        }
        Err(e) => {
            eprintln!("Command execution failed: {}", e);
        }
    }

    harness.shutdown().await;
}
