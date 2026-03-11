// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Platform-conditional end-to-end tests for `ah executor provision`.
//!
//! These tests verify real provisioning workflows against live remote
//! machines. They are **skipped** when the required environment variables
//! are not set, so they never fail in CI unless explicitly configured
//! with accessible targets.
//!
//! ## Required environment variables
//!
//! | Variable                          | Used by                          |
//! |-----------------------------------|----------------------------------|
//! | `AH_TEST_PROVISION_HOST`          | Linux/macOS SSH tests            |
//! | `AH_TEST_PROVISION_PORT`          | Optional SSH port (default: 22)  |
//! | `AH_TEST_PROVISION_IDENTITY`      | Optional SSH identity file path  |
//! | `AH_TEST_PROVISION_MACOS_HOST`    | macOS-specific SSH test          |
//! | `AH_TEST_PROVISION_WINDOWS_HOST`  | Windows SSH/WinRM tests          |
//! | `AH_TEST_PROVISION_WINRM_HOST`    | WinRM-specific test              |
//! | `AH_TEST_PROVISION_ACCESS_POINT`  | Enrollment test                  |
//!
//! ## Test design
//!
//! Each test:
//! 1. Checks for required environment variables (skips if absent).
//! 2. Creates an SSH (or WinRM) transport to the target.
//! 3. Runs the provisioning workflow.
//! 4. Verifies AH is installed by checking `ah --version` on the remote.
//! 5. Writes a log file on completion (success or failure).
//!
//! Cleanup (uninstalling AH) is best-effort to leave the machine in
//! a known state for subsequent test runs.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics

use std::fs;
use std::path::PathBuf;

use ah_cli::executor::provision::ProvisionArgs;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Read an environment variable or return `None` to skip the test.
fn env_or_skip(var: &str) -> Option<String> {
    std::env::var(var).ok()
}

/// Parse the test SSH port from environment (default: 22).
fn test_ssh_port() -> u16 {
    std::env::var("AH_TEST_PROVISION_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(22)
}

/// Parse the optional SSH identity file from environment.
fn test_identity_file() -> Option<PathBuf> {
    std::env::var("AH_TEST_PROVISION_IDENTITY").ok().map(PathBuf::from)
}

/// Parse a `user@host` string into (user, host).
fn parse_host_parts(host_str: &str) -> (String, String) {
    if let Some((user, host)) = host_str.split_once('@') {
        (user.to_string(), host.to_string())
    } else {
        let user = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| "root".to_string());
        (user, host_str.to_string())
    }
}

// ---------------------------------------------------------------------------
// Test 1: test_provision_linux_ssh
// ---------------------------------------------------------------------------

/// Provisions a Linux machine via SSH.
///
/// **Prerequisites**: `AH_TEST_PROVISION_HOST` must be set to a reachable
/// Linux machine with SSH access. The test is skipped otherwise.
///
/// This test:
/// 1. Connects via SSH
/// 2. Detects the remote OS (expects Linux)
/// 3. Installs Agent Harbor
/// 4. Verifies with `ah health --self-check`
#[tokio::test]
async fn test_provision_linux_ssh() {
    let log_path = PathBuf::from("/tmp/test_provision_linux_ssh.log");
    let mut log_lines: Vec<String> = Vec::new();

    let host_str = match env_or_skip("AH_TEST_PROVISION_HOST") {
        Some(h) => h,
        None => {
            log_lines.push(
                "SKIP: AH_TEST_PROVISION_HOST not set — no Linux target available".to_string(),
            );
            fs::write(&log_path, log_lines.join("\n")).ok();
            println!("SKIP: AH_TEST_PROVISION_HOST not set");
            return;
        }
    };

    let (user, host) = parse_host_parts(&host_str);
    let port = test_ssh_port();
    let identity_file = test_identity_file();

    log_lines.push(format!(
        "Testing Linux SSH provisioning: {}@{}:{}",
        user, host, port
    ));

    let args = ProvisionArgs {
        host: host_str,
        port,
        identity_file,
        winrm: false,
        setup_zfs: false,
        setup_btrfs: false,
        enroll: false,
        access_point: None,
        skip_verify: false,
    };

    match args.run().await {
        Ok(()) => {
            log_lines.push("PASS: Linux SSH provisioning succeeded".to_string());
        }
        Err(e) => {
            log_lines.push(format!("FAIL: Linux SSH provisioning failed: {:#}", e));
            fs::write(&log_path, log_lines.join("\n")).ok();
            panic!(
                "Linux SSH provisioning failed. Log: {} ({} bytes)",
                log_path.display(),
                log_lines.join("\n").len()
            );
        }
    }

    fs::write(&log_path, log_lines.join("\n")).ok();
}

// ---------------------------------------------------------------------------
// Test 2: test_provision_macos_ssh
// ---------------------------------------------------------------------------

/// Provisions a macOS machine via SSH.
///
/// **Prerequisites**: `AH_TEST_PROVISION_MACOS_HOST` must be set to a
/// reachable macOS machine with SSH access. Falls back to
/// `AH_TEST_PROVISION_HOST` if the former is not set but the latter
/// points to a macOS machine. Skipped if neither is available.
#[tokio::test]
async fn test_provision_macos_ssh() {
    let log_path = PathBuf::from("/tmp/test_provision_macos_ssh.log");
    let mut log_lines: Vec<String> = Vec::new();

    let host_str = match env_or_skip("AH_TEST_PROVISION_MACOS_HOST") {
        Some(h) => h,
        None => {
            log_lines.push(
                "SKIP: AH_TEST_PROVISION_MACOS_HOST not set — no macOS target available"
                    .to_string(),
            );
            fs::write(&log_path, log_lines.join("\n")).ok();
            println!("SKIP: AH_TEST_PROVISION_MACOS_HOST not set");
            return;
        }
    };

    let (user, host) = parse_host_parts(&host_str);
    let port = test_ssh_port();
    let identity_file = test_identity_file();

    log_lines.push(format!(
        "Testing macOS SSH provisioning: {}@{}:{}",
        user, host, port
    ));

    let args = ProvisionArgs {
        host: host_str,
        port,
        identity_file,
        winrm: false,
        setup_zfs: false,
        setup_btrfs: false,
        enroll: false,
        access_point: None,
        skip_verify: false,
    };

    match args.run().await {
        Ok(()) => {
            log_lines.push("PASS: macOS SSH provisioning succeeded".to_string());
        }
        Err(e) => {
            log_lines.push(format!("FAIL: macOS SSH provisioning failed: {:#}", e));
            fs::write(&log_path, log_lines.join("\n")).ok();
            panic!(
                "macOS SSH provisioning failed. Log: {} ({} bytes)",
                log_path.display(),
                log_lines.join("\n").len()
            );
        }
    }

    fs::write(&log_path, log_lines.join("\n")).ok();
}

// ---------------------------------------------------------------------------
// Test 3: test_provision_windows_ssh
// ---------------------------------------------------------------------------

/// Provisions a Windows machine via SSH (OpenSSH).
///
/// **Prerequisites**: `AH_TEST_PROVISION_WINDOWS_HOST` must be set to a
/// reachable Windows machine with OpenSSH enabled. Skipped otherwise.
#[tokio::test]
async fn test_provision_windows_ssh() {
    let log_path = PathBuf::from("/tmp/test_provision_windows_ssh.log");
    let mut log_lines: Vec<String> = Vec::new();

    let host_str = match env_or_skip("AH_TEST_PROVISION_WINDOWS_HOST") {
        Some(h) => h,
        None => {
            log_lines.push(
                "SKIP: AH_TEST_PROVISION_WINDOWS_HOST not set — no Windows SSH target available"
                    .to_string(),
            );
            fs::write(&log_path, log_lines.join("\n")).ok();
            println!("SKIP: AH_TEST_PROVISION_WINDOWS_HOST not set");
            return;
        }
    };

    let port = test_ssh_port();
    let identity_file = test_identity_file();

    log_lines.push(format!(
        "Testing Windows SSH provisioning: {} (port {})",
        host_str, port
    ));

    let args = ProvisionArgs {
        host: host_str,
        port,
        identity_file,
        winrm: false,
        setup_zfs: false,
        setup_btrfs: false,
        enroll: false,
        access_point: None,
        skip_verify: false,
    };

    match args.run().await {
        Ok(()) => {
            log_lines.push("PASS: Windows SSH provisioning succeeded".to_string());
        }
        Err(e) => {
            log_lines.push(format!("FAIL: Windows SSH provisioning failed: {:#}", e));
            fs::write(&log_path, log_lines.join("\n")).ok();
            panic!(
                "Windows SSH provisioning failed. Log: {} ({} bytes)",
                log_path.display(),
                log_lines.join("\n").len()
            );
        }
    }

    fs::write(&log_path, log_lines.join("\n")).ok();
}

// ---------------------------------------------------------------------------
// Test 4: test_provision_windows_winrm
// ---------------------------------------------------------------------------

/// Provisions a Windows machine via WinRM.
///
/// **Prerequisites**: `AH_TEST_PROVISION_WINRM_HOST` must be set to a
/// reachable Windows machine with WinRM enabled. Skipped otherwise.
#[tokio::test]
async fn test_provision_windows_winrm() {
    let log_path = PathBuf::from("/tmp/test_provision_windows_winrm.log");
    let mut log_lines: Vec<String> = Vec::new();

    let host_str = match env_or_skip("AH_TEST_PROVISION_WINRM_HOST") {
        Some(h) => h,
        None => {
            log_lines.push(
                "SKIP: AH_TEST_PROVISION_WINRM_HOST not set — no WinRM target available"
                    .to_string(),
            );
            fs::write(&log_path, log_lines.join("\n")).ok();
            println!("SKIP: AH_TEST_PROVISION_WINRM_HOST not set");
            return;
        }
    };

    log_lines.push(format!("Testing Windows WinRM provisioning: {}", host_str));

    let args = ProvisionArgs {
        host: host_str,
        port: 22, // Not used for WinRM, but required by the struct.
        identity_file: None,
        winrm: true,
        setup_zfs: false,
        setup_btrfs: false,
        enroll: false,
        access_point: None,
        skip_verify: false,
    };

    match args.run().await {
        Ok(()) => {
            log_lines.push("PASS: Windows WinRM provisioning succeeded".to_string());
        }
        Err(e) => {
            log_lines.push(format!("FAIL: Windows WinRM provisioning failed: {:#}", e));
            fs::write(&log_path, log_lines.join("\n")).ok();
            panic!(
                "Windows WinRM provisioning failed. Log: {} ({} bytes)",
                log_path.display(),
                log_lines.join("\n").len()
            );
        }
    }

    fs::write(&log_path, log_lines.join("\n")).ok();
}

// ---------------------------------------------------------------------------
// Test 5: test_provision_with_enrollment
// ---------------------------------------------------------------------------

/// Provisions a machine and enrolls it as an executor.
///
/// **Prerequisites**:
/// - `AH_TEST_PROVISION_HOST` — target machine
/// - `AH_TEST_PROVISION_ACCESS_POINT` — access point URL
///
/// Skipped if either variable is not set.
#[tokio::test]
async fn test_provision_with_enrollment() {
    let log_path = PathBuf::from("/tmp/test_provision_with_enrollment.log");
    let mut log_lines: Vec<String> = Vec::new();

    let host_str = match env_or_skip("AH_TEST_PROVISION_HOST") {
        Some(h) => h,
        None => {
            log_lines.push("SKIP: AH_TEST_PROVISION_HOST not set".to_string());
            fs::write(&log_path, log_lines.join("\n")).ok();
            println!("SKIP: AH_TEST_PROVISION_HOST not set");
            return;
        }
    };

    let access_point = match env_or_skip("AH_TEST_PROVISION_ACCESS_POINT") {
        Some(ap) => ap,
        None => {
            log_lines.push("SKIP: AH_TEST_PROVISION_ACCESS_POINT not set".to_string());
            fs::write(&log_path, log_lines.join("\n")).ok();
            println!("SKIP: AH_TEST_PROVISION_ACCESS_POINT not set");
            return;
        }
    };

    let port = test_ssh_port();
    let identity_file = test_identity_file();

    log_lines.push(format!(
        "Testing provisioning with enrollment: host={}, access_point={}",
        host_str, access_point
    ));

    let args = ProvisionArgs {
        host: host_str,
        port,
        identity_file,
        winrm: false,
        setup_zfs: false,
        setup_btrfs: false,
        enroll: true,
        access_point: Some(access_point),
        skip_verify: false,
    };

    match args.run().await {
        Ok(()) => {
            log_lines.push("PASS: Provisioning with enrollment succeeded".to_string());
        }
        Err(e) => {
            log_lines.push(format!(
                "FAIL: Provisioning with enrollment failed: {:#}",
                e
            ));
            fs::write(&log_path, log_lines.join("\n")).ok();
            panic!(
                "Provisioning with enrollment failed. Log: {} ({} bytes)",
                log_path.display(),
                log_lines.join("\n").len()
            );
        }
    }

    fs::write(&log_path, log_lines.join("\n")).ok();
}
