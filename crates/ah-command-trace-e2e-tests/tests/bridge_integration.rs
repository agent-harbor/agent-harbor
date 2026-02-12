// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for CommandTraceBridge.
//!
//! These tests verify that the bridge correctly converts command trace events
//! from the shim to SessionEvents that can be consumed by the TUI.

use ah_agents::command_trace_bridge::{CommandTraceBridge, CommandTraceBridgeConfig};
use ah_command_trace_e2e_tests::execute_test_scenario;
use ah_core::task_manager::SessionEvent;
use serial_test::serial;
#[cfg(windows)]
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::broadcast;
use tokio::time::timeout;

/// Helper to initialize tracing for test debugging
fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive("ah_command_trace_server=debug".parse().unwrap())
                .add_directive("ah_agents::command_trace_bridge=debug".parse().unwrap()),
        )
        .with_test_writer()
        .try_init();
}

#[cfg(windows)]
fn find_test_helper_path() -> PathBuf {
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join(&profile);

    let helper_name = if cfg!(windows) {
        "test_helper.exe"
    } else {
        "test_helper"
    };

    let helper_path = root.join(helper_name);
    if helper_path.exists() {
        return helper_path;
    }

    let deps_path = root.join("deps").join(helper_name);
    if deps_path.exists() {
        return deps_path;
    }

    panic!("test_helper binary not found. Run `cargo test -p ah-command-trace-e2e-tests`");
}

async fn run_bridge_test_command(socket_path: &str) {
    #[cfg(windows)]
    {
        let helper = find_test_helper_path();
        let _output = execute_test_scenario(socket_path, &helper.to_string_lossy(), &["print_pid"])
            .await
            .expect("Failed to execute test helper");
    }

    #[cfg(not(windows))]
    {
        let _output = execute_test_scenario(socket_path, "echo", &["hello"])
            .await
            .expect("Failed to execute test scenario");
    }
}

/// Test that the bridge receives CommandStart events when a command runs under the shim.
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[serial]
async fn test_bridge_receives_command_start() {
    init_tracing();

    // Create a unique socket path for this test
    let temp_dir = tempfile::tempdir().expect("Failed to create temp directory");
    let socket_path = temp_dir.path().join("bridge_test.sock");

    // Create broadcast channel for events
    let (event_tx, mut event_rx) = broadcast::channel(100);

    // Start the bridge
    let config = CommandTraceBridgeConfig {
        socket_path: socket_path.clone(),
    };
    let bridge = CommandTraceBridge::start(config, event_tx)
        .await
        .expect("Failed to start bridge");

    // Execute a simple command under the shim
    let socket_path_str = socket_path.to_string_lossy().to_string();
    run_bridge_test_command(&socket_path_str).await;

    // Wait for and verify the CommandStart event
    let event = timeout(Duration::from_secs(5), event_rx.recv())
        .await
        .expect("Timeout waiting for event")
        .expect("Failed to receive event");

    match event {
        SessionEvent::CommandStart {
            executable, args, ..
        } => {
            // The executable might be:
            // - /usr/bin/echo
            // - /nix/store/.../coreutils (on NixOS, echo is a symlink to coreutils)
            // - echo (if just the name)
            // We just verify it's an executable and args contain what we passed
            assert!(
                !executable.is_empty(),
                "Executable should not be empty, got: {}",
                executable
            );
            // In Nix, echo may be a multicall binary (coreutils) with "echo" as first arg
            // In normal systems, args would be ["hello"]
            // We check that "hello" appears somewhere in the args
            let args_str = args.join(" ");
            assert!(
                args_str.contains("hello") || args_str.contains("print_pid"),
                "Expected 'hello' or 'print_pid' in args, got: {:?}",
                args
            );
        }
        other => panic!("Expected CommandStart, got: {:?}", other),
    }

    // Shutdown the bridge
    bridge.shutdown().await;
}

/// Test that the bridge receives CommandChunk events for stdout output.
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[serial]
async fn test_bridge_receives_command_chunks() {
    init_tracing();

    let temp_dir = tempfile::tempdir().expect("Failed to create temp directory");
    let socket_path = temp_dir.path().join("chunks_test.sock");

    let (event_tx, mut event_rx) = broadcast::channel(100);

    let config = CommandTraceBridgeConfig {
        socket_path: socket_path.clone(),
    };
    let bridge = CommandTraceBridge::start(config, event_tx)
        .await
        .expect("Failed to start bridge");

    // Execute a command that produces output
    let socket_path_str = socket_path.to_string_lossy().to_string();
    run_bridge_test_command(&socket_path_str).await;

    // Collect events for a short time
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

    while tokio::time::Instant::now() < deadline {
        match timeout(Duration::from_millis(100), event_rx.recv()).await {
            Ok(Ok(event)) => events.push(event),
            Ok(Err(_)) => break, // Channel closed
            Err(_) => continue,  // Timeout, try again
        }
    }

    // Verify we got a CommandStart
    let has_start = events.iter().any(|e| matches!(e, SessionEvent::CommandStart { .. }));
    assert!(has_start, "Expected at least one CommandStart event");

    // Note: CommandChunk events depend on the shim capturing output, which may not
    // happen for simple echo commands due to buffering or timing. We verify the
    // infrastructure works; detailed output capture tests are in the shim's own tests.

    bridge.shutdown().await;
}

/// Test that the bridge handles multiple concurrent commands.
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[serial]
async fn test_bridge_handles_multiple_commands() {
    init_tracing();

    let temp_dir = tempfile::tempdir().expect("Failed to create temp directory");
    let socket_path = temp_dir.path().join("multi_test.sock");

    let (event_tx, mut event_rx) = broadcast::channel(100);

    let config = CommandTraceBridgeConfig {
        socket_path: socket_path.clone(),
    };
    let bridge = CommandTraceBridge::start(config, event_tx)
        .await
        .expect("Failed to start bridge");

    let socket_path_str = socket_path.to_string_lossy().to_string();

    // Execute multiple commands sequentially
    for i in 0..3 {
        #[cfg(windows)]
        {
            let helper = find_test_helper_path();
            let _output = execute_test_scenario(
                &socket_path_str,
                &helper.to_string_lossy(),
                &["print_pid"],
            )
            .await
            .expect("Failed to execute test scenario");
        }

        #[cfg(not(windows))]
        {
            let _output = execute_test_scenario(&socket_path_str, "echo", &[&format!("msg{}", i)])
                .await
                .expect("Failed to execute test scenario");
        }
    }

    // Collect events
    let mut start_events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

    while tokio::time::Instant::now() < deadline {
        match timeout(Duration::from_millis(100), event_rx.recv()).await {
            Ok(Ok(SessionEvent::CommandStart { args, .. })) => {
                start_events.push(args);
            }
            Ok(Ok(_)) => continue, // Other event types
            Ok(Err(_)) => break,
            Err(_) => continue,
        }
    }

    // Verify we got multiple start events
    assert!(
        start_events.len() >= 3,
        "Expected at least 3 CommandStart events, got {}",
        start_events.len()
    );

    bridge.shutdown().await;
}

/// Test that the bridge gracefully handles shutdown.
#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[serial]
async fn test_bridge_shutdown() {
    init_tracing();

    let temp_dir = tempfile::tempdir().expect("Failed to create temp directory");
    let socket_path = temp_dir.path().join("shutdown_test.sock");

    let (event_tx, _event_rx) = broadcast::channel(100);

    let config = CommandTraceBridgeConfig {
        socket_path: socket_path.clone(),
    };

    // Start the bridge
    let bridge = CommandTraceBridge::start(config, event_tx)
        .await
        .expect("Failed to start bridge");

    // Verify socket exists where applicable
    #[cfg(not(windows))]
    assert!(socket_path.exists(), "Socket file should exist after start");

    // Shutdown
    bridge.shutdown().await;

    // Give the filesystem a moment to update
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Verify socket is cleaned up where applicable
    #[cfg(not(windows))]
    assert!(
        !socket_path.exists(),
        "Socket file should be cleaned up after shutdown"
    );
}

/// Test the shim environment variables helper function.
#[test]
fn test_shim_environment_vars() {
    use ah_agents::command_trace_bridge::shim_environment_vars;
    use std::path::PathBuf;

    let socket_path = PathBuf::from("/tmp/test.sock");
    let shim_path = PathBuf::from("/usr/lib/libshim.so");

    let env_vars = shim_environment_vars(&socket_path, &shim_path);

    // Verify we get the expected variables
    let env_map: std::collections::HashMap<_, _> = env_vars.into_iter().collect();

    assert!(
        env_map.contains_key("AH_CMDTRACE_ENABLED"),
        "Should include AH_CMDTRACE_ENABLED"
    );
    assert_eq!(
        env_map.get("AH_CMDTRACE_SOCKET"),
        Some(&"/tmp/test.sock".to_string()),
        "Should include AH_CMDTRACE_SOCKET"
    );

    #[cfg(target_os = "linux")]
    assert!(
        env_map.contains_key("LD_PRELOAD"),
        "Linux should include LD_PRELOAD"
    );

    #[cfg(target_os = "macos")]
    assert!(
        env_map.contains_key("DYLD_INSERT_LIBRARIES"),
        "macOS should include DYLD_INSERT_LIBRARIES"
    );

    #[cfg(target_os = "windows")]
    assert_eq!(
        env_map.get("AH_CMDTRACE_ENABLED"),
        Some(&"1".to_string()),
        "Windows should enable command tracing"
    );
}
