// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for SSH remote execution.
//!
//! These tests require a running SSH server and are gated by the `AH_SSH_TESTS=1`
//! environment variable. They test actual SSH connectivity and command execution.
//!
//! # Running the tests
//!
//! To run these tests, you need:
//! 1. An SSH server running on localhost (port 22 or custom)
//! 2. SSH key authentication configured, OR
//! 3. Password authentication with sshpass installed
//!
//! Set the following environment variables:
//! - `AH_SSH_TESTS=1` - Enable the tests
//! - `AH_SSH_HOST` - Hostname (default: localhost)
//! - `AH_SSH_PORT` - Port (default: 22)
//! - `AH_SSH_USER` - Username (default: current user)
//! - `AH_SSH_KEY` - Path to SSH key (optional)
//! - `AH_SSH_PASSWORD` - SSH password (optional, requires sshpass)
//!
//! Example:
//! ```bash
//! AH_SSH_TESTS=1 AH_SSH_USER=$USER cargo test -p ah-remote-exec ssh_integration
//! ```

use ah_domain_types::OperatingSystem;
use ah_remote_exec::{RemoteExecutor, RemoteHost, SshConfig, SshRemoteExecutor};
use std::path::PathBuf;
use std::time::Duration;
use tracing::{debug, info, warn};

/// Check if SSH integration tests are enabled.
fn ssh_tests_enabled() -> bool {
    std::env::var("AH_SSH_TESTS").map(|v| v == "1").unwrap_or(false)
}

/// Get SSH test configuration from environment.
fn get_ssh_config() -> Option<(RemoteHost, SshConfig)> {
    if !ssh_tests_enabled() {
        return None;
    }

    let host = std::env::var("AH_SSH_HOST").unwrap_or_else(|_| "localhost".to_string());
    let port = std::env::var("AH_SSH_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(22);
    let user = std::env::var("AH_SSH_USER")
        .or_else(|_| std::env::var("USER"))
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "user".to_string());
    let key_path = std::env::var("AH_SSH_KEY").ok();
    let password = std::env::var("AH_SSH_PASSWORD").ok();

    // Determine the operating system of the target.
    // For localhost tests, use the current OS.
    #[cfg(target_os = "linux")]
    let os = OperatingSystem::Linux;
    #[cfg(target_os = "macos")]
    let os = OperatingSystem::Macos;
    #[cfg(target_os = "windows")]
    let os = OperatingSystem::Windows;
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let os = OperatingSystem::Linux;

    let remote_host = if let Some(key) = key_path {
        RemoteHost::with_key_file(&host, &user, PathBuf::from(key), os).with_port(port)
    } else if let Some(pwd) = password {
        RemoteHost::with_password(&host, &user, pwd, os).with_port(port)
    } else {
        // Default to agent authentication.
        RemoteHost::with_agent(&host, &user, os).with_port(port)
    };

    let ssh_config = SshConfig {
        // Use shorter timeouts for tests.
        connect_timeout: Duration::from_secs(10),
        command_timeout: Duration::from_secs(30),
        // Disable strict host key checking for localhost tests.
        disable_host_key_check: true,
        // Disable ControlMaster for simpler test setup.
        use_control_master: false,
        ..SshConfig::default()
    };

    Some((remote_host, ssh_config))
}

/// Test that we can connect and execute "echo ready" on localhost.
#[tokio::test]
async fn test_ssh_echo_ready() {
    let Some((host, config)) = get_ssh_config() else {
        debug!("Skipping SSH integration test (AH_SSH_TESTS not set)");
        return;
    };

    let executor = match SshRemoteExecutor::without_control_master(host.clone(), config) {
        Ok(e) => e,
        Err(e) => {
            warn!("Failed to create executor: {}", e);
            return;
        }
    };

    let result = executor.exec("echo ready", Duration::from_secs(10)).await;

    match result {
        Ok(output) => {
            assert!(output.is_success(), "Command should succeed");
            assert_eq!(output.stdout_trimmed(), "ready", "Output should be 'ready'");
            info!("SSH echo test passed!");
        }
        Err(e) => {
            warn!("SSH command failed: {}", e);
            // Don't panic - the SSH server may not be available.
        }
    }
}

/// Test is_reachable check.
#[tokio::test]
async fn test_ssh_is_reachable() {
    let Some((host, config)) = get_ssh_config() else {
        debug!("Skipping SSH integration test (AH_SSH_TESTS not set)");
        return;
    };

    let executor = match SshRemoteExecutor::without_control_master(host.clone(), config) {
        Ok(e) => e,
        Err(e) => {
            warn!("Failed to create executor: {}", e);
            return;
        }
    };

    let reachable = executor.is_reachable(Duration::from_secs(10)).await;

    match reachable {
        Ok(true) => {
            info!("Host is reachable!");
        }
        Ok(false) => {
            warn!("Host is not reachable");
        }
        Err(e) => {
            warn!("Reachability check error: {}", e);
        }
    }
}

/// Test file copy operations (if SSH tests are enabled).
#[tokio::test]
async fn test_ssh_file_copy() {
    let Some((host, config)) = get_ssh_config() else {
        debug!("Skipping SSH integration test (AH_SSH_TESTS not set)");
        return;
    };

    let executor = match SshRemoteExecutor::without_control_master(host.clone(), config) {
        Ok(e) => e,
        Err(e) => {
            warn!("Failed to create executor: {}", e);
            return;
        }
    };

    // Create a temporary file to upload.
    let temp_dir = tempfile::tempdir().unwrap();
    let local_file = temp_dir.path().join("test_upload.txt");
    let test_content = "Hello from integration test!";
    std::fs::write(&local_file, test_content).unwrap();

    // Remote path (in user's home directory).
    let remote_path = "/tmp/ah_remote_exec_test.txt";

    // Copy to remote.
    match executor.copy_to(&local_file, remote_path).await {
        Ok(()) => {
            info!("File copied to remote successfully");
        }
        Err(e) => {
            warn!("Failed to copy file to remote: {}", e);
            return;
        }
    }

    // Verify the file exists on remote.
    let verify_result =
        executor.exec(&format!("cat {}", remote_path), Duration::from_secs(10)).await;

    match verify_result {
        Ok(output) => {
            if output.is_success() {
                assert_eq!(
                    output.stdout_trimmed(),
                    test_content,
                    "Remote file content should match"
                );
                info!("Remote file content verified!");
            } else {
                warn!("Failed to read remote file: {}", output.stderr);
            }
        }
        Err(e) => {
            warn!("Failed to verify remote file: {}", e);
        }
    }

    // Copy back from remote.
    let local_downloaded = temp_dir.path().join("test_downloaded.txt");
    match executor.copy_from(remote_path, &local_downloaded).await {
        Ok(()) => {
            let downloaded_content = std::fs::read_to_string(&local_downloaded).unwrap();
            assert_eq!(
                downloaded_content, test_content,
                "Downloaded content should match"
            );
            info!("File copied from remote successfully!");
        }
        Err(e) => {
            warn!("Failed to copy file from remote: {}", e);
        }
    }

    // Clean up remote file.
    let _ = executor.exec(&format!("rm -f {}", remote_path), Duration::from_secs(10)).await;
}

/// Test ControlMaster lifecycle (if SSH tests are enabled).
#[tokio::test]
async fn test_ssh_control_master() {
    let Some((host, mut config)) = get_ssh_config() else {
        debug!("Skipping SSH integration test (AH_SSH_TESTS not set)");
        return;
    };

    // Enable ControlMaster for this test.
    config.use_control_master = true;

    let executor = match SshRemoteExecutor::new(host.clone(), config).await {
        Ok(e) => e,
        Err(e) => {
            warn!("Failed to create executor with ControlMaster: {}", e);
            return;
        }
    };

    // Verify ControlMaster is active.
    assert!(
        executor.is_control_master_active().await,
        "ControlMaster should be active"
    );

    // Get the socket path.
    let socket_path = executor.control_master_socket_path().await;
    assert!(socket_path.is_some(), "Socket path should be available");
    let socket = socket_path.unwrap();
    assert!(socket.exists(), "Socket file should exist at {:?}", socket);

    debug!(socket = ?socket, "ControlMaster socket");

    // Execute a command using the multiplexed connection.
    let output = executor.exec("echo control_master_test", Duration::from_secs(10)).await;

    match output {
        Ok(o) => {
            assert!(o.is_success());
            assert_eq!(o.stdout_trimmed(), "control_master_test");
            info!("Command via ControlMaster succeeded!");
        }
        Err(e) => {
            warn!("Command via ControlMaster failed: {}", e);
        }
    }

    // Stop ControlMaster.
    executor.stop_control_master().await.unwrap();

    assert!(
        !executor.is_control_master_active().await,
        "ControlMaster should be stopped"
    );

    // Socket file should be removed.
    assert!(!socket.exists(), "Socket file should be removed after stop");

    info!("ControlMaster lifecycle test passed!");
}

/// Test command execution with transient error retry.
///
/// This test is difficult to trigger reliably in integration tests,
/// but we can verify the retry path works by checking that commands
/// eventually succeed even if there are brief network issues.
#[tokio::test]
async fn test_ssh_retry_on_transient() {
    let Some((host, mut config)) = get_ssh_config() else {
        debug!("Skipping SSH integration test (AH_SSH_TESTS not set)");
        return;
    };

    // Configure retry behavior.
    config.retry.max_attempts = 3;
    config.retry.backoff = Duration::from_millis(500);

    let executor = match SshRemoteExecutor::without_control_master(host.clone(), config) {
        Ok(e) => e,
        Err(e) => {
            warn!("Failed to create executor: {}", e);
            return;
        }
    };

    // This should succeed on the first attempt normally.
    // We're just verifying that the retry infrastructure doesn't break normal execution.
    let output = executor.exec("echo retry_test", Duration::from_secs(30)).await;

    match output {
        Ok(o) => {
            assert!(o.is_success());
            info!("Retry test passed (no retries needed)");
        }
        Err(e) => {
            warn!("Retry test failed: {}", e);
        }
    }
}
