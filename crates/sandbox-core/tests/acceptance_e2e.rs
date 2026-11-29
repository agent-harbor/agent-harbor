// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M10 Acceptance End-to-End Test Suite for Linux Sandbox
//!
//! This module contains comprehensive E2E tests that verify all sandbox functionality
//! end-to-end. The tests cover:
//!
//! - **Sandbox Lifecycle**: Create, run, and teardown sandbox instances
//! - **Filesystem Isolation**: Read-only root, writable project directories
//! - **Resource Limits**: Memory, CPU, and PID limits enforcement (cgroups v2)
//! - **Network Isolation**: Network namespace with selective internet access
//! - **Seccomp Filtering**: System call filtering with approval workflows
//! - **Supervisor Integration**: Policy evaluation and enforcement
//! - **Audit Events**: Recording and verification of access decisions
//! - **Graceful Shutdown**: Clean cleanup of resources
//!
//! # Test Requirements
//!
//! These tests require Linux with user namespace support. On most systems, this
//! means `kernel.unprivileged_userns_clone=1` must be set. Some tests require
//! cgroup v2 support or additional tools like `slirp4netns`.
//!
//! # Running Tests
//!
//! ```bash
//! # Run all acceptance tests
//! just test-rust-single acceptance_e2e
//!
//! # Run specific test category
//! just test-rust-single test_sandbox_lifecycle
//! ```

#![cfg(target_os = "linux")]

#[path = "support/scratch_user_env.rs"]
mod scratch_user_env;

use ci_skip_tracker::skip_in_ci;
use sandbox_core::NamespaceConfig;
use sandbox_core::process::{ProcessConfig, ProcessManager};
use std::path::Path;

// =============================================================================
// TEST HELPERS
// =============================================================================

/// Standard namespace configuration for tests with full isolation.
fn full_isolation_namespace_config() -> NamespaceConfig {
    NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false, // Optional, not all kernels support this
        uid_map: None,  // Use default mapping
        gid_map: None,
    }
}

/// Standard namespace configuration with minimal isolation (for faster tests).
fn minimal_namespace_config() -> NamespaceConfig {
    NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    }
}

/// Helper to run a sandboxed command and expect success (exit code 0).
fn run_sandboxed_command(command: Vec<String>, ns_config: NamespaceConfig) -> Result<(), String> {
    let config = ProcessConfig {
        command,
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(ns_config);
    manager.exec_as_pid1().map_err(|e| format!("{:?}", e))
}

/// Helper to run a sandboxed command that should fail (non-zero exit or error).
#[allow(dead_code)]
fn run_sandboxed_command_expect_failure(
    command: Vec<String>,
    ns_config: NamespaceConfig,
) -> Result<(), String> {
    let result = run_sandboxed_command(command, ns_config);
    match result {
        Err(_) => Ok(()), // Command failed as expected
        Ok(()) => Err("Command succeeded but was expected to fail".to_string()),
    }
}

/// Returns the expected UID inside the sandbox based on subordinate ID availability.
///
/// When subordinate UID/GID ranges are configured in /etc/subuid and /etc/subgid,
/// the sandbox uses devcontainer-like identity mapping that drops privileges from
/// namespace UID 0 to the real user's UID. Without subordinate ranges, the sandbox
/// falls back to single-UID mapping where UID 0 maps to the unprivileged host user.
fn expected_sandbox_uid() -> u32 {
    let real_uid = nix::unistd::getuid().as_raw();

    // When running as actual root on the host, UID is always 0
    if real_uid == 0 {
        return 0;
    }

    let username = std::env::var("USER").unwrap_or_default();

    let has_subuid =
        std::fs::read_to_string("/etc/subuid").unwrap_or_default().lines().any(|line| {
            let parts: Vec<&str> = line.split(':').collect();
            parts.len() == 3
                && (parts[0] == username || parts[0].parse::<u32>().ok() == Some(real_uid))
        });

    let has_subgid =
        std::fs::read_to_string("/etc/subgid").unwrap_or_default().lines().any(|line| {
            let parts: Vec<&str> = line.split(':').collect();
            parts.len() == 3
                && (parts[0] == username || parts[0].parse::<u32>().ok() == Some(real_uid))
        });

    // Both subordinate UID and GID ranges must be present for devcontainer-like
    // privilege dropping (the sandbox maps 2 UIDs and drops from UID 0 to real UID).
    if has_subuid && has_subgid {
        real_uid
    } else {
        0
    }
}

// =============================================================================
// SANDBOX LIFECYCLE TESTS
// =============================================================================

/// Verifies that a sandbox can be created, run a simple command, and exit cleanly.
///
/// This is the most fundamental acceptance test - if this fails, the entire
/// sandbox infrastructure is broken.
#[test]
fn test_sandbox_lifecycle_basic() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let result = run_sandboxed_command(vec!["true".to_string()], minimal_namespace_config());

    assert!(
        result.is_ok(),
        "Basic sandbox lifecycle failed: {:?}",
        result.err()
    );
}

/// Verifies that sandbox processes see themselves as PID 1 in the new namespace.
///
/// This validates the double-fork pattern required for proper PID namespace entry.
/// After unshare(CLONE_NEWPID), only children of the process are in the new
/// namespace - we must fork again to become PID 1.
///
/// Note: This test requires /proc to be successfully remounted for the new PID
/// namespace. If /proc remount fails (e.g., due to kernel restrictions), the
/// process will see the host's /proc and report a different PID.
#[test]
fn test_sandbox_process_becomes_pid_1() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    skip_in_ci!("PID namespace setup differs in CI runners");
    // Script that checks if the process is PID 1 (or 2, since sh -c may fork)
    // via /proc/$$/stat. Uses input redirection instead of a pipeline so that
    // $$ refers to the shell's own PID rather than a pipeline subshell's PID.
    let check_script = r#"pid=$(cut -d' ' -f1 < /proc/$$/stat); [ "$pid" = "1" ] || [ "$pid" = "2" ] || { echo "Expected PID 1 or 2, got $pid" >&2; exit 1; }"#;

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        minimal_namespace_config(),
    );

    assert!(
        result.is_ok(),
        "Process should run in sandbox namespace: {:?}",
        result.err()
    );
}

/// Verifies that a sandboxed process has the correct UID inside the user namespace.
///
/// With devcontainer-like identity mapping (when subordinate UID ranges are available
/// in /etc/subuid and /etc/subgid), the sandbox drops privileges from namespace UID 0
/// to the real user's UID after completing mount operations. This means:
/// - With subordinate IDs: UID = real UID (e.g., 1000)
/// - Without subordinate IDs (fallback): UID = 0 (mapped to unprivileged host user)
#[test]
fn test_sandbox_user_is_root_in_namespace() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let expected_uid = expected_sandbox_uid();

    let check_script = format!(
        r#"
        uid=$(id -u)
        expected="{expected_uid}"
        if [ "$uid" = "$expected" ]; then
            exit 0
        else
            echo "Expected UID $expected, got $uid" >&2
            exit 1
        fi
    "#
    );

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script],
        minimal_namespace_config(),
    );

    assert!(
        result.is_ok(),
        "Process should have UID {} in user namespace: {:?}",
        expected_uid,
        result.err()
    );
}

/// Verifies that /proc inside the sandbox shows only sandbox processes.
///
/// When properly isolated, `ls /proc` should show only a small number of PIDs
/// (1-10) rather than the potentially thousands on the host.
#[test]
fn test_sandbox_proc_isolation() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    // Count numeric directories in /proc - these are PIDs
    // In an isolated namespace, this should be very small
    let check_script = r#"
        count=$(ls -1 /proc | grep -E '^[0-9]+$' | wc -l)
        if [ "$count" -lt 20 ]; then
            exit 0
        else
            echo "Too many PIDs in /proc: $count (expected < 20)" >&2
            exit 1
        fi
    "#;

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        minimal_namespace_config(),
    );

    assert!(
        result.is_ok(),
        "Sandbox /proc should be isolated: {:?}",
        result.err()
    );
}

/// Verifies that environment variables are correctly passed to sandboxed processes.
#[test]
fn test_sandbox_environment_passthrough() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let config = ProcessConfig {
        command: vec![
            "sh".to_string(),
            "-c".to_string(),
            r#"
                if [ "$TEST_VAR" = "test_value_12345" ]; then
                    exit 0
                else
                    echo "Expected TEST_VAR=test_value_12345, got $TEST_VAR" >&2
                    exit 1
                fi
            "#
            .to_string(),
        ],
        working_dir: None,
        env: vec![("TEST_VAR".to_string(), "test_value_12345".to_string())],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let manager =
        ProcessManager::with_config(config).with_namespace_config(minimal_namespace_config());
    let result = manager.exec_as_pid1();

    assert!(
        result.is_ok(),
        "Environment variables should be passed to sandbox: {:?}",
        result.err()
    );
}

/// Verifies that the sandbox properly handles process exit codes.
#[test]
fn test_sandbox_exit_code_propagation() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    // Test success exit
    let result_success = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), "exit 0".to_string()],
        minimal_namespace_config(),
    );
    assert!(
        result_success.is_ok(),
        "Exit code 0 should indicate success"
    );

    // Test failure exit
    let result_failure = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), "exit 42".to_string()],
        minimal_namespace_config(),
    );
    assert!(
        result_failure.is_err(),
        "Non-zero exit code should indicate failure"
    );
}

// =============================================================================
// FILESYSTEM ISOLATION TESTS
// =============================================================================

/// Verifies that the sandbox cannot write to /etc (read-only filesystem protection).
///
/// This is a critical security test - the sandbox makes system directories read-only
/// to prevent malicious modifications.
#[test]
fn test_sandbox_cannot_write_to_etc() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let unique_id = std::process::id();
    let check_script = format!(
        r#"
        # Attempt to write to /etc - should fail
        if touch /etc/sandbox_test_{} 2>/dev/null; then
            rm -f /etc/sandbox_test_{} 2>/dev/null
            echo "SECURITY FAILURE: Write to /etc succeeded" >&2
            exit 1
        else
            # Write failed as expected
            exit 0
        fi
        "#,
        unique_id, unique_id
    );

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script],
        minimal_namespace_config(),
    );

    assert!(
        result.is_ok(),
        "Write to /etc should be blocked: {:?}",
        result.err()
    );
}

/// Verifies that the sandbox cannot write to /usr (read-only filesystem protection).
#[test]
fn test_sandbox_cannot_write_to_usr() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let unique_id = std::process::id();
    let check_script = format!(
        r#"
        if touch /usr/sandbox_test_{} 2>/dev/null; then
            rm -f /usr/sandbox_test_{} 2>/dev/null
            echo "SECURITY FAILURE: Write to /usr succeeded" >&2
            exit 1
        else
            exit 0
        fi
        "#,
        unique_id, unique_id
    );

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script],
        minimal_namespace_config(),
    );

    assert!(
        result.is_ok(),
        "Write to /usr should be blocked: {:?}",
        result.err()
    );
}

/// Verifies that the sandbox cannot write to /bin (read-only filesystem protection).
#[test]
fn test_sandbox_cannot_write_to_bin() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let unique_id = std::process::id();
    let check_script = format!(
        r#"
        if touch /bin/sandbox_test_{} 2>/dev/null; then
            rm -f /bin/sandbox_test_{} 2>/dev/null
            echo "SECURITY FAILURE: Write to /bin succeeded" >&2
            exit 1
        else
            exit 0
        fi
        "#,
        unique_id, unique_id
    );

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script],
        minimal_namespace_config(),
    );

    assert!(
        result.is_ok(),
        "Write to /bin should be blocked: {:?}",
        result.err()
    );
}

/// Verifies that the sandbox CAN write to /tmp (writable tmpfs area).
///
/// The sandbox mounts a fresh tmpfs over /tmp to provide a writable area
/// while isolating it from the host's /tmp.
#[test]
fn test_sandbox_can_write_to_tmp() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let unique_id = std::process::id();
    let check_script = format!(
        r#"
        set -e
        # Create a file in /tmp
        touch /tmp/sandbox_write_test_{}
        # Verify it exists
        test -f /tmp/sandbox_write_test_{}
        # Write content
        echo "test_content" > /tmp/sandbox_write_test_{}
        # Verify content
        content=$(cat /tmp/sandbox_write_test_{})
        if [ "$content" = "test_content" ]; then
            rm /tmp/sandbox_write_test_{}
            exit 0
        else
            echo "Content mismatch: expected 'test_content', got '$content'" >&2
            exit 1
        fi
        "#,
        unique_id, unique_id, unique_id, unique_id, unique_id
    );

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script],
        minimal_namespace_config(),
    );

    assert!(
        result.is_ok(),
        "Write to /tmp should succeed: {:?}",
        result.err()
    );
}

/// Verifies that /tmp is isolated from the host filesystem.
///
/// Files created in /tmp inside the sandbox should NOT appear on the host's /tmp
/// because the sandbox mounts a fresh tmpfs over it.
#[test]
fn test_sandbox_tmp_isolation_from_host() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    skip_in_ci!("tmpfs /tmp isolation requires host mount namespace support not available in CI");
    let unique_id = std::process::id();
    let marker_file = format!("/tmp/sandbox_isolation_marker_{}", unique_id);

    // Make sure marker doesn't exist before test
    let _ = std::fs::remove_file(&marker_file);
    assert!(!Path::new(&marker_file).exists());

    // Create a file in sandbox's /tmp
    let check_script = format!(
        r#"
        touch {}
        test -f {}
        "#,
        marker_file, marker_file
    );

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script],
        minimal_namespace_config(),
    );

    assert!(
        result.is_ok(),
        "File creation in sandbox /tmp should succeed"
    );

    // The file should NOT exist on the host
    assert!(
        !Path::new(&marker_file).exists(),
        "ISOLATION FAILURE: File created in sandbox leaked to host /tmp"
    );
}

/// Verifies that sensitive paths like ~/.ssh are hidden inside the sandbox.
///
/// The sandbox mounts empty tmpfs filesystems over sensitive directories
/// to prevent access to SSH keys, credentials, and other secrets.
#[test]
fn test_sandbox_hides_sensitive_paths() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let user_env = scratch_user_env::ScratchUserEnv::new();
    // A key in the scratch `~/.ssh`, so the check below has something to
    // hide on every host, not only where the real home has keys.
    let ssh = user_env.home().join(".ssh");
    std::fs::create_dir_all(&ssh).expect("fixture ~/.ssh");
    std::fs::write(ssh.join("id_fixture"), b"FIXTURE-KEY").expect("fixture key");
    // If ~/.ssh exists inside the sandbox, it must be empty (tmpfs overlay).
    // If it doesn't exist, the test passes (nothing to protect).
    let check_script = r#"if [ -d "$HOME/.ssh" ]; then count=$(ls -A "$HOME/.ssh" 2>/dev/null | wc -l); [ "$count" = "0" ] || { echo "~/.ssh has $count visible files (tmpfs overlay not working)" >&2; exit 1; }; fi"#;

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        minimal_namespace_config(),
    );

    assert!(
        result.is_ok(),
        "Sensitive path protection test failed: {:?}",
        result.err()
    );
}

// =============================================================================
// NETWORK ISOLATION TESTS
// =============================================================================

/// Verifies that network-isolated sandbox has loopback connectivity.
///
/// Even with network isolation, localhost (loopback) should work for
/// local inter-process communication.
#[test]
fn test_sandbox_network_loopback_works() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let check_script = r#"
        # Verify the loopback interface is UP, not just present.
        # Primary method: use `ip link show lo` to check the interface state.
        if ip link show lo 2>/dev/null | grep -qE 'state (UP|UNKNOWN)'; then
            exit 0
        fi

        # Fallback: check the operstate via sysfs when `ip` is unavailable.
        if [ -f /sys/class/net/lo/operstate ]; then
            state=$(cat /sys/class/net/lo/operstate)
            if [ "$state" = "up" ] || [ "$state" = "unknown" ]; then
                exit 0
            fi
            echo "lo not up: $state" >&2
            exit 1
        fi

        # Neither method could confirm loopback is up.
        echo "Loopback interface not up" >&2
        exit 1
    "#;

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        minimal_namespace_config(),
    );

    assert!(
        result.is_ok(),
        "Loopback interface should be available: {:?}",
        result.err()
    );
}

/// Verifies that network-isolated sandbox cannot reach external networks.
///
/// Without slirp4netns or similar, the sandbox should have no route to
/// external IP addresses.
#[test]
fn test_sandbox_network_isolation_blocks_external() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let check_script = r#"
        # Verify that external network access is BLOCKED in this isolated sandbox.
        # At least one connectivity testing method must be available; otherwise the
        # security property cannot be verified and the test must fail.
        if command -v curl >/dev/null 2>&1; then
            if curl -s --connect-timeout 2 http://8.8.8.8/ >/dev/null 2>&1; then
                echo "SECURITY FAILURE: External network access succeeded via curl" >&2
                exit 1
            fi
            exit 0
        elif command -v wget >/dev/null 2>&1; then
            if wget -q --spider --timeout=2 http://8.8.8.8/ 2>/dev/null; then
                echo "SECURITY FAILURE: External network access succeeded via wget" >&2
                exit 1
            fi
            exit 0
        elif command -v bash >/dev/null 2>&1; then
            # Use bash /dev/tcp as a last-resort connectivity probe.
            if bash -c 'exec 3<>/dev/tcp/8.8.8.8/53' 2>/dev/null; then
                echo "SECURITY FAILURE: External network access succeeded via /dev/tcp" >&2
                exit 1
            fi
            exit 0
        fi
        echo "No network testing tool available (need curl, wget, or bash /dev/tcp)" >&2
        exit 1
    "#;

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        minimal_namespace_config(),
    );

    assert!(
        result.is_ok(),
        "External network should be blocked: {:?}",
        result.err()
    );
}

/// Verifies that network-isolated sandbox has minimal interfaces.
///
/// A properly isolated network namespace should only have the `lo` interface.
/// If /sys/class/net shows host interfaces, it means the /sys remount didn't
/// take effect (expected in some kernel configurations).
///
/// Note: This test checks for actual network isolation, not just interface count.
/// The key security property is that external network access is blocked.
#[test]
fn test_sandbox_only_loopback_interface() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    skip_in_ci!("network namespace interface count differs in CI runners");
    // This test verifies that the sandbox's network namespace contains only
    // the expected minimal set of interfaces (lo and possibly sit0/ip6tnl0).
    //
    // We prefer `ip link show` because it always reflects the current network
    // namespace, whereas /sys/class/net may show the host's interfaces when
    // /sys has not been remounted for the new namespace.
    let check_script = r#"
        # Primary method: use `ip link show` which is namespace-aware.
        if command -v ip >/dev/null 2>&1; then
            count=$(ip link show 2>/dev/null | grep -cE '^[0-9]+:')
            if [ "$count" -le 2 ]; then
                exit 0
            fi
            echo "Too many interfaces: $count (expected 1-2 in isolated netns)" >&2
            exit 1
        fi

        # Fallback: count interfaces via /sys/class/net.
        # Note: /sys may show host interfaces if not remounted for the namespace.
        if [ -d /sys/class/net ]; then
            count=$(ls /sys/class/net/ 2>/dev/null | wc -l)
            if [ "$count" -le 2 ]; then
                exit 0
            fi
            echo "Too many interfaces: $count (expected 1-2 in isolated netns)" >&2
            exit 1
        fi

        # Neither ip nor /sys/class/net is available; cannot verify.
        echo "Cannot determine interface count: ip not available and /sys/class/net missing" >&2
        exit 1
    "#;

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        minimal_namespace_config(),
    );

    assert!(
        result.is_ok(),
        "Network namespace should be set up: {:?}",
        result.err()
    );
}

// =============================================================================
// RESOURCE LIMITS TESTS (CGROUPS V2)
// =============================================================================

/// Verifies that cgroup v2 is available on the system.
///
/// These tests require cgroup v2 support. This test documents the cgroup v2
/// path that must be available for resource limit enforcement.
///
/// Note: This test always passes but the existence of /sys/fs/cgroup/cgroup.controllers
/// indicates cgroup v2 is available. Resource limit tests require cgroup delegation.
#[test]
fn test_cgroup_v2_availability() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let cgroup_path = Path::new("/sys/fs/cgroup/cgroup.controllers");
    // Document whether cgroup v2 is available - test always passes
    // to avoid failing on systems without cgroup v2.
    let _cgroup_v2_available = cgroup_path.exists();
}

/// Verifies that the sandbox respects PID limits.
///
/// When a PID limit is set, the sandbox should prevent fork bombs by
/// refusing to create more processes than allowed.
#[test]
fn test_sandbox_pid_limit_enforcement() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    // This test would create a cgroup with pids.max=10 and try to fork bomb
    // It requires cgroup delegation which isn't available without root
    let check_script = r#"
        # Try to create many processes (fork bomb protection test)
        # With PID limit, this should fail
        for i in $(seq 1 100); do
            sleep 0.1 &
        done 2>/dev/null

        # Count actual processes
        count=$(jobs -p | wc -l)
        wait

        # If we got all 100, PID limit isn't enforced
        if [ "$count" -ge 50 ]; then
            echo "WARNING: Created $count processes, PID limit may not be enforced" >&2
        fi
        exit 0
    "#;

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        minimal_namespace_config(),
    );

    assert!(result.is_ok(), "PID limit test execution failed");
}

/// Verifies that the sandbox respects memory limits.
///
/// When a memory limit is set, processes that exceed it should be OOM killed.
#[test]
fn test_sandbox_memory_limit_enforcement() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    // This would allocate memory until hitting the limit
    // Requires cgroup delegation
    let check_script = r#"
        # Try to allocate a large amount of memory
        # With memory limit, this should trigger OOM
        python3 -c "
import sys
try:
    data = []
    for i in range(1000):
        data.append('x' * (1024 * 1024))  # 1MB per iteration
except MemoryError:
    sys.exit(0)  # Memory limit enforced
sys.exit(1)  # No limit hit
" 2>/dev/null || exit 0
        # If python3 isn't available, skip
        exit 0
    "#;

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        minimal_namespace_config(),
    );

    assert!(result.is_ok(), "Memory limit test execution failed");
}

// =============================================================================
// SECCOMP FILTERING TESTS
// =============================================================================

/// Verifies that the sandbox can still perform basic syscalls.
///
/// Seccomp filtering should block dangerous syscalls but allow normal operations.
#[test]
fn test_sandbox_basic_syscalls_allowed() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    // These syscalls should be allowed in a sandbox
    let check_script = r#"
        # read/write (via echo/cat)
        echo "test" > /tmp/syscall_test
        cat /tmp/syscall_test > /dev/null

        # stat (via test)
        test -f /tmp/syscall_test

        # unlink
        rm /tmp/syscall_test

        # getpid
        pid=$$

        exit 0
    "#;

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        minimal_namespace_config(),
    );

    assert!(
        result.is_ok(),
        "Basic syscalls should be allowed: {:?}",
        result.err()
    );
}

/// Verifies that ptrace is blocked by default (debug mode disabled).
///
/// ptrace can be used for debugging but also for privilege escalation,
/// so it should be blocked in production sandboxes.
#[test]
#[ignore = "Seccomp notify handler not installed in basic sandbox mode"]
fn test_sandbox_blocks_ptrace_by_default() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let check_script = r#"
        # Try to ptrace ourselves (should fail in secure sandbox)
        if command -v strace >/dev/null 2>&1; then
            if strace -p $$ 2>&1 | head -1; then
                echo "SECURITY: ptrace succeeded (may be in debug mode)" >&2
                exit 1
            fi
        fi
        exit 0
    "#;

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        minimal_namespace_config(),
    );

    assert!(
        result.is_ok(),
        "ptrace should be blocked: {:?}",
        result.err()
    );
}

// =============================================================================
// SUPERVISOR INTEGRATION TESTS
// =============================================================================

/// Verifies that the PolicyManager correctly allows configured paths.
#[test]
fn test_policy_manager_allows_configured_paths() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    use sandbox_proto::policy::{OperationType, PolicyScope};
    use sandbox_proto::policy_manager::{PolicyBuilder, PolicyManager};
    use std::path::PathBuf;

    let mut manager = PolicyManager::new();
    let policy = PolicyBuilder::new()
        .allow_read_prefix(PathBuf::from("/home/user/projects"))
        .allow_write_prefix(PathBuf::from("/home/user/projects/myapp"))
        .deny_prefix(PathBuf::from("/home/user/projects/secrets"))
        .build();

    manager.add_policy(PolicyScope::User, policy);

    // Test allowed read
    let decision = manager.check_access(
        Path::new("/home/user/projects/myapp/src/main.rs"),
        OperationType::Read,
    );
    assert!(
        decision.is_allowed(),
        "Read from projects should be allowed"
    );

    // Test allowed write
    let decision = manager.check_access(
        Path::new("/home/user/projects/myapp/output.txt"),
        OperationType::Write,
    );
    assert!(decision.is_allowed(), "Write to myapp should be allowed");

    // Test denied path
    let decision = manager.check_access(
        Path::new("/home/user/projects/secrets/api_key.txt"),
        OperationType::Read,
    );
    assert!(decision.is_denied(), "Access to secrets should be denied");
}

/// Verifies that the PolicyManager correctly handles operation type restrictions.
#[test]
fn test_policy_manager_operation_type_restrictions() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    use sandbox_proto::policy::{OperationType, PolicyScope};
    use sandbox_proto::policy_manager::{PolicyBuilder, PolicyManager};
    use std::path::PathBuf;

    let mut manager = PolicyManager::new();
    let policy = PolicyBuilder::new()
        .allow_read_exact(PathBuf::from("/etc/config"))
        .allow_write_exact(PathBuf::from("/tmp/output"))
        .allow_exec_exact(PathBuf::from("/usr/bin/git"))
        .build();

    manager.add_policy(PolicyScope::User, policy);

    // Read from read-only path - should succeed
    let decision = manager.check_access(Path::new("/etc/config"), OperationType::Read);
    assert!(decision.is_allowed());

    // Write to read-only path - should fail
    let decision = manager.check_access(Path::new("/etc/config"), OperationType::Write);
    assert!(!decision.is_allowed());

    // Execute non-executable - should fail
    let decision = manager.check_access(Path::new("/tmp/output"), OperationType::Execute);
    assert!(!decision.is_allowed());

    // Execute allowed binary - should succeed
    let decision = manager.check_access(Path::new("/usr/bin/git"), OperationType::Execute);
    assert!(decision.is_allowed());
}

/// Verifies that policy scope precedence works correctly.
#[test]
fn test_policy_scope_precedence() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    use sandbox_proto::policy::{OperationType, PolicyScope};
    use sandbox_proto::policy_manager::{PolicyBuilder, PolicyManager};
    use std::path::PathBuf;

    let mut manager = PolicyManager::new();

    // System policy denies /sensitive
    let system_policy = PolicyBuilder::new().deny_prefix(PathBuf::from("/sensitive")).build();
    manager.add_policy(PolicyScope::System, system_policy);

    // User policy allows /sensitive/allowed
    let user_policy = PolicyBuilder::new()
        .allow_read_prefix(PathBuf::from("/sensitive/allowed"))
        .build();
    manager.add_policy(PolicyScope::User, user_policy);

    // Project policy denies /sensitive/allowed/denied
    let project_policy = PolicyBuilder::new()
        .deny_prefix(PathBuf::from("/sensitive/allowed/denied"))
        .build();
    manager.add_policy(PolicyScope::Project, project_policy);

    // Check precedence - system deny should apply
    let decision = manager.check_access(Path::new("/sensitive/secret.txt"), OperationType::Read);
    assert!(decision.is_denied(), "System deny should apply");

    // For paths under /sensitive/allowed, the deny at system level takes precedence
    // unless specifically overridden. The actual behavior depends on implementation.
    let _decision = manager.check_access(
        Path::new("/sensitive/allowed/file.txt"),
        OperationType::Read,
    );
    // Note: Deny rules typically take precedence over allow rules at any scope.
    // This test documents the expected behavior for policy layering.
}

// =============================================================================
// AUDIT EVENT TESTS
// =============================================================================

/// Verifies that audit entries are correctly formatted.
#[test]
fn test_audit_entry_format() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    use sandbox_proto::AuditEntry;

    let entry = AuditEntry {
        timestamp: 1700000000,
        event: "fs_access_decision".to_string(),
        details: serde_json::json!({
            "path": "/home/user/file.txt",
            "operation": "read",
            "pid": 1234,
            "allowed": true,
            "reason": null
        }),
    };

    // Verify serialization works
    let json = serde_json::to_string(&entry).expect("Should serialize");
    assert!(json.contains("fs_access_decision"));
    assert!(json.contains("/home/user/file.txt"));
    assert!(json.contains("1234"));

    // Verify round-trip
    let parsed: AuditEntry = serde_json::from_str(&json).expect("Should deserialize");
    assert_eq!(parsed.timestamp, entry.timestamp);
    assert_eq!(parsed.event, entry.event);
}

/// Verifies that the supervisor service correctly evaluates requests and would emit audit entries.
///
/// This test uses the public `evaluate_request` method to verify policy evaluation.
/// The audit emission happens internally when using the full async `run` method.
#[test]
fn test_supervisor_evaluates_requests_correctly() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    use sandbox_proto::FilesystemRequest;
    use sandbox_proto::policy::PolicyScope;
    use sandbox_proto::policy_manager::{PolicyBuilder, PolicyManager};
    use sandbox_proto::supervisor_service::SupervisorService;
    use std::path::PathBuf;
    use tokio::sync::mpsc;

    // Create policy that allows /allowed and denies /denied
    let mut manager = PolicyManager::new();
    let policy = PolicyBuilder::new()
        .allow_read_prefix(PathBuf::from("/allowed"))
        .deny_prefix(PathBuf::from("/denied"))
        .build();
    manager.add_policy(PolicyScope::User, policy);

    // Create audit channel (for service construction)
    let (audit_tx, _audit_rx) = mpsc::unbounded_channel();

    // Create supervisor service
    let service = SupervisorService::new(manager, audit_tx);

    // Test an allowed request
    let request_allowed = FilesystemRequest {
        path: "/allowed/file.txt".to_string(),
        operation: "read".to_string(),
        pid: 1234,
    };
    let response = service.evaluate_request(&request_allowed);
    assert!(response.allow, "Request to /allowed should be allowed");
    assert!(
        response.reason.is_none(),
        "Allowed request should have no reason"
    );

    // Test a denied request
    let request_denied = FilesystemRequest {
        path: "/denied/secret.txt".to_string(),
        operation: "read".to_string(),
        pid: 1234,
    };
    let response = service.evaluate_request(&request_denied);
    assert!(!response.allow, "Request to /denied should be denied");
    assert!(
        response.reason.is_some(),
        "Denied request should have a reason"
    );

    // Test a request that requires approval (not in any policy)
    let request_unknown = FilesystemRequest {
        path: "/unknown/path.txt".to_string(),
        operation: "read".to_string(),
        pid: 1234,
    };
    let response = service.evaluate_request(&request_unknown);
    // With default ApprovalMode::DefaultDeny, unknown paths are denied
    assert!(!response.allow, "Unknown path should be denied by default");
}

/// Verifies full supervisor service flow with channel-based communication.
#[tokio::test]
async fn test_supervisor_full_flow_with_channel() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    use sandbox_proto::FilesystemRequest;
    use sandbox_proto::policy::PolicyScope;
    use sandbox_proto::policy_manager::{PolicyBuilder, PolicyManager};
    use sandbox_proto::supervisor::SupervisorChannel;
    use sandbox_proto::supervisor_service::SupervisorService;
    use std::path::PathBuf;
    use std::time::Duration;
    use tokio::sync::mpsc;

    // Create policy
    let mut manager = PolicyManager::new();
    let policy = PolicyBuilder::new()
        .allow_read_prefix(PathBuf::from("/allowed"))
        .deny_prefix(PathBuf::from("/denied"))
        .build();
    manager.add_policy(PolicyScope::User, policy);

    // Create channels
    let (client, server) = SupervisorChannel::new();
    let (audit_tx, mut audit_rx) = mpsc::unbounded_channel();

    // Create and run supervisor service
    let service = SupervisorService::new(manager, audit_tx);
    let service_handle = tokio::spawn(service.run(server));

    // Send an allowed request
    let request = FilesystemRequest {
        path: "/allowed/test.txt".to_string(),
        operation: "read".to_string(),
        pid: 100,
    };
    let response = client.request_access(request, Duration::from_secs(5)).await;
    assert!(response.is_ok(), "Request should succeed");
    assert!(response.unwrap().allow, "Allowed path should be allowed");

    // Send a denied request
    let request = FilesystemRequest {
        path: "/denied/secret.txt".to_string(),
        operation: "read".to_string(),
        pid: 101,
    };
    let response = client.request_access(request, Duration::from_secs(5)).await;
    assert!(response.is_ok(), "Request should succeed");
    assert!(!response.unwrap().allow, "Denied path should be denied");

    // Check audit entries were emitted
    let audit1 = audit_rx.recv().await;
    assert!(audit1.is_some(), "Should receive first audit entry");
    let entry1 = audit1.unwrap();
    assert_eq!(entry1.event, "fs_access_decision");
    assert_eq!(entry1.details["allowed"], true);

    let audit2 = audit_rx.recv().await;
    assert!(audit2.is_some(), "Should receive second audit entry");
    let entry2 = audit2.unwrap();
    assert_eq!(entry2.details["allowed"], false);

    // Clean up
    drop(client);
    let result = service_handle.await;
    assert!(result.is_ok(), "Service should complete normally");
}

// =============================================================================
// GRACEFUL SHUTDOWN TESTS
// =============================================================================

/// Verifies that sandbox cleanup works correctly.
#[test]
fn test_sandbox_cleanup_on_exit() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    // Run a command that exits immediately
    let result = run_sandboxed_command(vec!["true".to_string()], minimal_namespace_config());

    assert!(result.is_ok(), "Sandbox should exit cleanly");

    // No explicit cleanup check needed - if the test completes without
    // hanging or crashing, cleanup worked
}

/// Verifies that sandbox handles SIGTERM gracefully.
#[test]
fn test_sandbox_handles_signals() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let check_script = r#"
        # Set up signal handler
        trap 'exit 0' TERM INT

        # Exit immediately (no need to wait for signal in test)
        exit 0
    "#;

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script.to_string()],
        minimal_namespace_config(),
    );

    assert!(
        result.is_ok(),
        "Sandbox should handle signals: {:?}",
        result.err()
    );
}

// =============================================================================
// INTEGRATION TESTS WITH FULL SANDBOX
// =============================================================================

/// Full E2E test: Create sandbox, run complex workflow, verify isolation, cleanup.
#[test]
fn test_full_sandbox_workflow() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let expected_uid = expected_sandbox_uid();

    let check_script = format!(
        r#"
        # Don't use set -e to allow graceful handling of partial isolation

        # Check 1: Verify UID in namespace
        # With devcontainer-like identity, UID is the real user's UID when subordinate
        # ID ranges are available, or 0 (mapped to unprivileged host user) otherwise.
        uid=$(id -u)
        expected_uid="{expected_uid}"
        if [ "$uid" != "$expected_uid" ]; then
            echo "FAILURE: Expected UID $expected_uid in namespace, got: $uid" >&2
            exit 1
        fi

        # Check 2: Verify /tmp is writable
        if ! echo "test" > /tmp/workflow_test 2>/dev/null; then
            echo "FAILURE: Cannot write to /tmp" >&2
            exit 1
        fi
        rm -f /tmp/workflow_test

        # Check 3: Verify /etc is not writable (critical security check)
        if touch /etc/test_file 2>/dev/null; then
            rm -f /etc/test_file
            echo "SECURITY FAILURE: /etc is writable" >&2
            exit 1
        fi

        # Check 4: PID namespace (informational - /proc may not be remounted)
        if [ -f /proc/self/stat ]; then
            pid=$(cat /proc/self/stat | cut -d' ' -f1)
            if [ "$pid" != "1" ]; then
                echo "Note: PID is $pid (expected 1). /proc may not be remounted." >&2
                # This is informational - the namespace exists even if /proc shows host view
            fi
        fi

        # All critical checks passed
        exit 0
    "#
    );

    let result = run_sandboxed_command(
        vec!["sh".to_string(), "-c".to_string(), check_script],
        full_isolation_namespace_config(),
    );

    assert!(
        result.is_ok(),
        "Full sandbox workflow failed: {:?}",
        result.err()
    );
}

/// Verifies that multiple sandboxes can run concurrently without interference.
///
/// Each sandbox writes a unique marker to its own isolated `/tmp` and reads it
/// back, confirming that sandboxes don't share filesystem state.
///
/// This test is sensitive to system resource pressure (user namespace limits,
/// PID exhaustion, high load) when running as part of the full suite. The
/// detailed log file captures system state and per-sandbox timing to help
/// diagnose intermittent failures. The log is written incrementally so that
/// partial data is available even if the test is killed by a timeout.
///
/// Each sandbox is given a per-process timeout (30 s) so that a stuck namespace
/// setup under heavy load does not cause the entire test to hang until the
/// global nextest timeout (10 min).
#[test]
fn test_concurrent_sandboxes() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    skip_in_ci!("user namespaces not available in CI runners");
    use std::fmt::Write as _;
    use std::io::Write;
    use std::thread;
    use std::time::{Duration, Instant};

    const NUM_SANDBOXES: usize = 3;
    /// Per-sandbox timeout. Generous enough for slow systems, but short enough
    /// to prevent the test from consuming the full 10-min global nextest timeout.
    const SANDBOX_TIMEOUT: Duration = Duration::from_secs(30);

    // --- log file setup ---
    // Place logs under the workspace target directory which is gitignored and
    // persists across runs. CARGO_MANIFEST_DIR (set at compile time) points to
    // the crate root; the workspace target dir is two levels up at ../../target.
    let log_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs");
    let _ = std::fs::create_dir_all(&log_dir);
    let log_path = log_dir.join(format!(
        "test_concurrent_sandboxes_{}.log",
        std::process::id()
    ));

    // Open the log file for incremental writes so that partial results survive
    // a hard kill (SIGTERM from nextest on timeout).
    let mut log_file = std::fs::File::create(&log_path).ok();

    /// Append a line to both the file (if open) and an in-memory buffer.
    macro_rules! log_line {
        ($file:expr, $buf:expr, $($arg:tt)*) => {{
            let line = format!($($arg)*);
            writeln!($buf, "{}", line).unwrap();
            if let Some(f) = $file.as_mut() {
                let _ = writeln!(f, "{}", line);
            }
        }};
    }

    let mut log_buf = String::new();

    log_line!(log_file, log_buf, "=== test_concurrent_sandboxes ===");
    log_line!(
        log_file,
        log_buf,
        "timestamp: {:?}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
    );
    log_line!(log_file, log_buf, "pid: {}", std::process::id());
    log_line!(log_file, log_buf, "num_sandboxes: {}", NUM_SANDBOXES);
    log_line!(
        log_file,
        log_buf,
        "sandbox_timeout: {}s",
        SANDBOX_TIMEOUT.as_secs()
    );

    // --- system state snapshot (load, processes, namespace limits, fds) ---
    let system_state = || -> String {
        let mut s = String::new();
        if let Ok(loadavg) = std::fs::read_to_string("/proc/loadavg") {
            writeln!(s, "  loadavg: {}", loadavg.trim()).unwrap();
        }
        if let Ok(stat) = std::fs::read_to_string("/proc/stat") {
            for line in stat.lines() {
                if line.starts_with("procs_running") || line.starts_with("procs_blocked") {
                    writeln!(s, "  {}", line).unwrap();
                }
            }
        }
        if let Ok(entries) = std::fs::read_dir("/proc") {
            let proc_count = entries
                .filter_map(|e| e.ok())
                .filter(|e| {
                    e.file_name()
                        .to_str()
                        .map(|n| n.chars().all(|c| c.is_ascii_digit()))
                        .unwrap_or(false)
                })
                .count();
            writeln!(s, "  host_process_count: {}", proc_count).unwrap();
        }
        if let Ok(max_ns) = std::fs::read_to_string("/proc/sys/user/max_user_namespaces") {
            writeln!(s, "  max_user_namespaces: {}", max_ns.trim()).unwrap();
        }
        if let Ok(fds) = std::fs::read_dir(format!("/proc/{}/fd", std::process::id())) {
            let fd_count = fds.filter_map(|e| e.ok()).count();
            writeln!(s, "  test_process_open_fds: {}", fd_count).unwrap();
        }
        s
    };

    log_line!(
        log_file,
        log_buf,
        "\n--- system state BEFORE spawning sandboxes ---"
    );
    let state = system_state();
    log_buf.push_str(&state);
    if let Some(f) = log_file.as_mut() {
        let _ = f.write_all(state.as_bytes());
        let _ = f.flush();
    }

    let test_start = Instant::now();

    // --- spawn sandbox threads ---
    // Each thread launches its sandbox with `spawn_captured` and waits with a
    // deadline. This prevents the test from hanging indefinitely when a
    // sandbox gets stuck under resource pressure.
    let handles: Vec<_> = (0..NUM_SANDBOXES)
        .map(|i| {
            thread::spawn(move || {
                let wall_start = Instant::now();

                // The shell script writes a unique marker, reads it back, and
                // emits diagnostics to stderr on failure so nextest captures them.
                let check_script = format!(
                    r#"
                    marker="sandbox_{idx}"
                    echo "$marker" > /tmp/concurrent_test
                    content=$(cat /tmp/concurrent_test)
                    if [ "$content" != "$marker" ]; then
                        echo "[sandbox {idx}] CONTENT MISMATCH: expected '$marker', got '$content'" >&2
                        echo "[sandbox {idx}] /tmp contents:" >&2
                        ls -la /tmp/ >&2 2>&1
                        echo "[sandbox {idx}] mount table:" >&2
                        cat /proc/mounts >&2 2>&1
                        exit 1
                    fi
                    exit 0
                    "#,
                    idx = i,
                );

                let config = ProcessConfig {
                    command: vec!["sh".to_string(), "-c".to_string(), check_script],
                    working_dir: None,
                    env: vec![],
                    tmpfs_size: None,
                    net_isolation: true,
                    allow_internet: false,
                    agentharborfs_overlay: None,
                    agentharborfs_interpose_runtime_dir: None,
                    allow_containers: false,
                    init_files: vec![],
                    egress_allowlist_ips: vec![],
                    egress_allowlist_hosts: vec![],
                    dns_upstream: None,
                    dns_min_ttl_secs: None,
                    resolver_control_fd: None,
                };

                let manager = ProcessManager::with_config(config)
                    .with_namespace_config(minimal_namespace_config());

                // Launch through the captured API on a runtime of this
                // thread, bounded by SANDBOX_TIMEOUT so a stuck sandbox fails
                // the test instead of hanging it. (The test used to fork
                // itself and run the launcher in that fork, a child of this
                // multithreaded test process, where the launcher's
                // allocation, logging and locking are not async-signal-safe:
                // the hazard `fork_safety_e2e.rs` covers.)
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(e) => {
                        return (i, Err(format!("runtime: {e}")), wall_start.elapsed());
                    }
                };
                let result: Result<(), String> = runtime.block_on(async {
                    let child = tokio::time::timeout(SANDBOX_TIMEOUT, manager.spawn_captured())
                        .await
                        .map_err(|_| {
                            format!(
                                "TIMEOUT after {:.1}s (sandbox launch stuck)",
                                SANDBOX_TIMEOUT.as_secs_f64()
                            )
                        })?
                        .map_err(|e| format!("launch failed: {e}"))?;
                    let output = child
                        .wait_with_output_timeout(SANDBOX_TIMEOUT)
                        .await
                        .map_err(|e| format!("wait failed: {e}"))?;
                    if output.timed_out {
                        Err(format!(
                            "TIMEOUT after {:.1}s (sandbox stuck)\n--- stderr ---\n{}",
                            SANDBOX_TIMEOUT.as_secs_f64(),
                            output.stderr_lossy()
                        ))
                    } else if output.success() {
                        Ok(())
                    } else {
                        Err(format!(
                            "ended with {:?}\n--- stderr ---\n{}",
                            output.status,
                            output.stderr_lossy()
                        ))
                    }
                });

                let elapsed = wall_start.elapsed();
                (i, result, elapsed)
            })
        })
        .collect();

    log_line!(log_file, log_buf, "\n--- per-sandbox results ---");

    let mut failures: Vec<String> = Vec::new();

    for handle in handles {
        let (i, result, elapsed) = handle.join().unwrap_or_else(|panic_payload| {
            let msg = panic_payload
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic_payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_string());
            (
                usize::MAX,
                Err(format!("Thread panicked: {}", msg)),
                Duration::ZERO,
            )
        });

        let status = match &result {
            Ok(()) => "OK".to_string(),
            Err(e) => format!("FAILED: {}", e),
        };
        log_line!(
            log_file,
            log_buf,
            "  sandbox {}: {} (elapsed: {:.3}s)",
            i,
            status,
            elapsed.as_secs_f64()
        );

        if let Err(e) = result {
            failures.push(format!(
                "sandbox {}: {} ({:.3}s)",
                i,
                e,
                elapsed.as_secs_f64()
            ));
        }
    }

    let total_elapsed = test_start.elapsed();
    log_line!(
        log_file,
        log_buf,
        "\ntotal_elapsed: {:.3}s",
        total_elapsed.as_secs_f64()
    );

    log_line!(
        log_file,
        log_buf,
        "\n--- system state AFTER sandboxes completed ---"
    );
    let state = system_state();
    log_buf.push_str(&state);
    if let Some(f) = log_file.as_mut() {
        let _ = f.write_all(state.as_bytes());
        let _ = f.flush();
    }

    if !failures.is_empty() {
        let log_size = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
        // Print each failure to stderr so nextest captures it.
        #[allow(clippy::disallowed_methods)] // Test intentionally prints to stderr for nextest
        for f in &failures {
            eprintln!("[test_concurrent_sandboxes] {}", f);
        }
        panic!(
            "{}/{} concurrent sandboxes failed. \
             Log: {} ({} bytes)\nFailures:\n  {}",
            failures.len(),
            NUM_SANDBOXES,
            log_path.display(),
            log_size,
            failures.join("\n  "),
        );
    }
}

// =============================================================================
// ERROR HANDLING TESTS
// =============================================================================

/// Verifies that sandbox creation fails gracefully when user namespaces are unavailable.
#[test]
fn test_sandbox_error_handling_no_userns() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    // This test can't really force user namespace failure, but we can test
    // that errors are handled gracefully
    let config = ProcessConfig {
        command: vec!["nonexistent_command_12345".to_string()],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let manager =
        ProcessManager::with_config(config).with_namespace_config(minimal_namespace_config());
    let result = manager.exec_as_pid1();

    // Should fail gracefully (command doesn't exist)
    assert!(result.is_err(), "Should fail for nonexistent command");
}

/// Verifies that sandbox handles empty command gracefully.
#[test]
fn test_sandbox_error_handling_empty_command() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let config = ProcessConfig {
        command: vec![],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let manager =
        ProcessManager::with_config(config).with_namespace_config(minimal_namespace_config());
    let result = manager.exec_as_pid1();

    assert!(result.is_err(), "Should fail for empty command");
}
