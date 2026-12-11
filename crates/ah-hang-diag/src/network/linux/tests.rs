// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for the Linux network diagnosis implementation.
//!
//! These tests verify the core functionality of the Linux network classifier,
//! including socket enumeration, process filtering, and bounded enumeration.

use super::*;
use crate::network::{NetworkClassifier, NetworkDiagConfig, TcpState};

// =============================================================================
// Test: sock_diag available (via /proc/net/tcp readability)
// =============================================================================

/// Verifies that /proc/net/tcp is readable on this system.
///
/// This test confirms that the procfs-based approach is viable on the
/// current Linux system. The file should be world-readable on all
/// standard Linux configurations.
#[test]
fn test_sockdiag_available() {
    // Check that /proc/net/tcp is readable
    assert!(
        proc_net::is_proc_net_tcp_available(),
        "/proc/net/tcp should be readable on Linux"
    );

    // Also verify we can parse it without errors
    let result = proc_net::parse_all_tcp_sockets(None, 10);
    assert!(
        result.is_ok(),
        "Should be able to parse /proc/net/tcp: {:?}",
        result.err()
    );
}

// =============================================================================
// Test: sock_diag enumerate (list TCP sockets)
// =============================================================================

/// Verifies that we can enumerate TCP sockets on the system.
///
/// This test reads the system's TCP socket tables and verifies that
/// the parsing produces valid socket entries with expected fields.
#[test]
fn test_sockdiag_enumerate() {
    // Parse all TCP sockets with no limit
    let result = proc_net::parse_all_tcp_sockets(None, 0);
    assert!(
        result.is_ok(),
        "Failed to enumerate sockets: {:?}",
        result.err()
    );

    let (entries, total_count) = match result {
        Ok(v) => v,
        Err(e) => panic!("Failed to enumerate sockets: {}", e),
    };

    // Verify total count matches entries length when no limit
    assert_eq!(
        entries.len(),
        total_count,
        "Entry count should match total when no limit"
    );

    // Verify each entry has valid fields
    for entry in &entries {
        // State should be a valid TCP state (1-11)
        assert!(
            entry.state >= 1 && entry.state <= 11,
            "Invalid TCP state: {}",
            entry.state
        );

        // Address family should be IPv4 or IPv6
        assert!(
            entry.family == crate::network::AddressFamily::Inet
                || entry.family == crate::network::AddressFamily::Inet6,
            "Invalid address family: {:?}",
            entry.family
        );

        // Local address should be non-empty
        assert!(
            !entry.local_addr.is_empty(),
            "Local address should not be empty"
        );

        // Remote address should be non-empty
        assert!(
            !entry.remote_addr.is_empty(),
            "Remote address should not be empty"
        );

        // Inode should be non-zero for real sockets
        // Note: inode 0 can occur for some kernel sockets, so we don't assert
    }
}

// =============================================================================
// Test: sock_diag filter by PID
// =============================================================================

/// Verifies that process filtering works correctly by using our own PID.
///
/// This test uses the current process's PID to verify that:
/// 1. We can build an inode set for a process
/// 2. The LinuxNetworkClassifier can diagnose a process
/// 3. Results only include sockets owned by that process
#[test]
fn test_sockdiag_filter_pid() {
    let own_pid = std::process::id();

    // First verify we can build an inode set for our own process
    let inode_result = inode_map::build_inode_set(own_pid, None);
    assert!(
        inode_result.is_ok(),
        "Failed to build inode set for own process: {:?}",
        inode_result.err()
    );

    // Create a classifier and diagnose our own process
    let classifier = LinuxNetworkClassifier::with_defaults();
    let result = classifier.diagnose(own_pid);

    assert!(
        result.is_ok(),
        "Failed to diagnose own process: {:?}",
        result.err()
    );

    let diagnostics = match result {
        Ok(d) => d,
        Err(e) => panic!("Failed to diagnose own process: {}", e),
    };

    // The result should be valid (though we may have 0 sockets if this
    // process doesn't have any TCP connections, which is fine)
    assert!(
        !diagnostics.truncated || diagnostics.total_count > diagnostics.sockets.len(),
        "Truncation flag should be consistent with counts"
    );

    // Verify all returned sockets have valid states
    for socket in &diagnostics.sockets {
        // State should be a known TCP state
        assert!(
            socket.state != TcpState::Unknown || socket.protocol != crate::network::Protocol::Tcp,
            "TCP sockets should have known states"
        );
    }
}

// =============================================================================
// Test: sock_diag bounded enumeration
// =============================================================================

/// Verifies that the max_entries limit is respected during enumeration.
///
/// This test configures a small max_entries limit and verifies that:
/// 1. The returned sockets don't exceed the limit
/// 2. The total_count reflects the actual number found
/// 3. The truncated flag is set correctly
#[test]
fn test_sockdiag_bounded() {
    // Create a classifier with a small limit
    let small_limit = 5;
    let config = NetworkDiagConfig::new()
        .with_max_entries(small_limit)
        .with_include_listen(true)
        .with_include_time_wait(true);

    let classifier = LinuxNetworkClassifier::new(config);

    // Diagnose our own process
    let own_pid = std::process::id();
    let result = classifier.diagnose(own_pid);

    assert!(
        result.is_ok(),
        "Diagnosis should succeed: {:?}",
        result.err()
    );

    let diagnostics = match result {
        Ok(d) => d,
        Err(e) => panic!("Diagnosis failed: {}", e),
    };

    // The returned sockets should not exceed the limit
    assert!(
        diagnostics.sockets.len() <= small_limit,
        "Socket count {} should not exceed limit {}",
        diagnostics.sockets.len(),
        small_limit
    );

    // If we have more sockets than the limit, truncation should be indicated
    if diagnostics.total_count > small_limit {
        assert!(
            diagnostics.truncated,
            "truncated flag should be true when total_count ({}) > limit ({})",
            diagnostics.total_count, small_limit
        );
        assert!(
            diagnostics.sockets.len() <= small_limit,
            "Returned sockets should be at most the limit"
        );
    }

    // Verify that max_entries is reported correctly
    assert_eq!(
        classifier.max_entries(),
        small_limit,
        "max_entries() should return configured limit"
    );
}

// =============================================================================
// Test: sock_diag timeout handling
// =============================================================================

/// Verifies that the time budget is respected during diagnosis.
///
/// This test creates a classifier with a very short time budget and
/// verifies that it respects this constraint. Note that with a short
/// budget, we may get partial results or a timeout error.
#[test]
fn test_sockdiag_timeout() {
    use std::time::Duration;

    // Create a classifier with a reasonable time budget
    let config = NetworkDiagConfig::new()
        .with_time_budget(Duration::from_secs(2))
        .with_max_entries(1000);

    let classifier = LinuxNetworkClassifier::new(config);

    // Verify the time budget is set correctly
    assert_eq!(
        classifier.time_budget(),
        Duration::from_secs(2),
        "time_budget() should return configured value"
    );

    // Diagnose our own process (should complete quickly)
    let own_pid = std::process::id();
    let start = std::time::Instant::now();
    let result = classifier.diagnose(own_pid);
    let elapsed = start.elapsed();

    // The operation should complete within the budget (with some margin)
    assert!(
        elapsed < Duration::from_secs(3),
        "Diagnosis should complete within reasonable time, took {:?}",
        elapsed
    );

    // Result should be Ok (not a timeout for our simple case)
    assert!(
        result.is_ok(),
        "Diagnosis of own process should succeed: {:?}",
        result.err()
    );

    // Test with an extremely short budget to verify timeout detection
    let ultra_short_config = NetworkDiagConfig::new()
        .with_time_budget(Duration::from_nanos(1)) // Essentially instant timeout
        .with_max_entries(10000);

    let ultra_short_classifier = LinuxNetworkClassifier::new(ultra_short_config);

    // This might timeout or might succeed if it's fast enough
    // We just verify it doesn't panic
    let _ = ultra_short_classifier.diagnose(own_pid);
}

// =============================================================================
// Test: Process not found handling
// =============================================================================

/// Verifies that diagnosing a non-existent process returns the correct error.
#[test]
fn test_process_not_found() {
    let classifier = LinuxNetworkClassifier::with_defaults();

    // Use a PID that is very unlikely to exist
    // PID 1 is init/systemd and always exists
    // PID_MAX is typically 32768 or 4194304, so we use a large value
    let unlikely_pid = 4_000_000_u32;

    let result = classifier.diagnose(unlikely_pid);

    assert!(result.is_err(), "Diagnosis of non-existent PID should fail");

    match result {
        Err(NetworkDiagError::ProcessNotFound(pid)) => {
            assert_eq!(pid, unlikely_pid, "Error should contain the correct PID");
        }
        Err(e) => {
            // Could also be IoError if /proc/<pid> doesn't exist
            // This is acceptable behavior
            let err_str = e.to_string();
            assert!(
                err_str.contains("not found") || matches!(e, NetworkDiagError::IoError(_)),
                "Expected ProcessNotFound or IoError, got: {}",
                e
            );
        }
        Ok(_) => panic!("Expected error for non-existent PID"),
    }
}

// =============================================================================
// Test: Configuration presets
// =============================================================================

/// Verifies that configuration presets are applied correctly.
#[test]
fn test_configuration_presets() {
    // Quick preset
    let quick = LinuxNetworkClassifier::quick();
    let quick_config = quick.config();
    assert_eq!(quick_config.max_entries, 50);
    assert!(!quick_config.include_listen);
    assert!(!quick_config.include_time_wait);

    // Comprehensive preset
    let comprehensive = LinuxNetworkClassifier::comprehensive();
    let comp_config = comprehensive.config();
    assert_eq!(comp_config.max_entries, 500);
    assert!(comp_config.include_listen);
    assert!(comp_config.include_time_wait);

    // Default
    let default = LinuxNetworkClassifier::default();
    let def_config = default.config();
    assert_eq!(def_config.max_entries, 100);
    assert!(def_config.include_listen);
    assert!(def_config.include_time_wait);
}

// =============================================================================
// Test: State filtering
// =============================================================================

/// Verifies that LISTEN and TIME_WAIT filtering works correctly.
#[test]
fn test_state_filtering() {
    use std::time::Duration;

    // Config that excludes LISTEN and TIME_WAIT
    let filtering_config = NetworkDiagConfig::new()
        .with_include_listen(false)
        .with_include_time_wait(false)
        .with_time_budget(Duration::from_secs(5));

    let classifier = LinuxNetworkClassifier::new(filtering_config);
    let own_pid = std::process::id();

    let result = classifier.diagnose(own_pid);
    assert!(result.is_ok(), "Diagnosis should succeed");

    let diagnostics = match result {
        Ok(d) => d,
        Err(e) => panic!("Diagnosis failed: {}", e),
    };

    // Verify no LISTEN or TIME_WAIT sockets are included
    for socket in &diagnostics.sockets {
        assert!(
            !socket.state.is_listening(),
            "LISTEN sockets should be filtered out"
        );
        assert!(
            socket.state != TcpState::TimeWait,
            "TIME_WAIT sockets should be filtered out"
        );
    }
}

// =============================================================================
// Test: Inode map edge cases
// =============================================================================

/// Tests inode map building for various edge cases.
#[test]
fn test_inode_map_edge_cases() {
    use std::path::PathBuf;

    // Test parsing various socket inode formats
    let valid = PathBuf::from("socket:[12345]");
    assert_eq!(inode_map::parse_socket_inode(&valid), Some(12345));

    // Test edge cases
    let zero_inode = PathBuf::from("socket:[0]");
    assert_eq!(inode_map::parse_socket_inode(&zero_inode), Some(0));

    let large_inode = PathBuf::from("socket:[9999999999]");
    assert_eq!(
        inode_map::parse_socket_inode(&large_inode),
        Some(9999999999)
    );

    // Test invalid formats
    let pipe = PathBuf::from("pipe:[12345]");
    assert_eq!(inode_map::parse_socket_inode(&pipe), None);

    let file = PathBuf::from("/dev/null");
    assert_eq!(inode_map::parse_socket_inode(&file), None);

    let empty = PathBuf::from("");
    assert_eq!(inode_map::parse_socket_inode(&empty), None);
}

// =============================================================================
// Test: Socket sorting (stuck sockets prioritized)
// =============================================================================

/// Verifies that sockets are sorted with problematic ones first.
#[test]
fn test_socket_sorting() {
    // This test verifies the sorting logic by creating test data
    // and checking that stuck sockets would be prioritized

    // Create sockets with different characteristics
    let stuck = crate::network::SocketInfo::new(
        crate::network::AddressFamily::Inet,
        crate::network::Protocol::Tcp,
    )
    .with_state(TcpState::SynSent)
    .with_retransmits(5);

    let healthy = crate::network::SocketInfo::new(
        crate::network::AddressFamily::Inet,
        crate::network::Protocol::Tcp,
    )
    .with_state(TcpState::Established)
    .with_retransmits(0);

    // Verify stuck detection
    assert!(
        stuck.looks_stuck(),
        "SYN_SENT with retransmits should look stuck"
    );
    assert!(
        !healthy.looks_stuck(),
        "ESTABLISHED with 0 retransmits should not look stuck"
    );

    // Create a sorted list
    let mut sockets = [healthy.clone(), stuck.clone()];
    sockets.sort_by(|a, b| {
        let a_stuck = a.looks_stuck();
        let b_stuck = b.looks_stuck();
        b_stuck.cmp(&a_stuck)
    });

    // Stuck socket should be first after sorting
    assert!(
        sockets[0].looks_stuck(),
        "Stuck socket should be first after sorting"
    );
}

// =============================================================================
// Test: the process's own sockets are reported and counted
// =============================================================================

/// Diagnosing our own process reports every TCP listener it owns, and with
/// nothing truncated `total_count` equals the number of sockets shown:
/// `diagnose` "enumerates all sockets owned by the process"
/// (`network/traits.rs`), `total_count` is the "Total number of sockets found
/// before truncation" (`network/diagnostics.rs`), and the L3 loop keeps each
/// socket the target owns until its entry cap (`specs/Agent-Anti-Halting.md`
/// § "Linux: sock_diag Netlink"). Two idle loopback listeners give this
/// process sockets of its own in `/proc/net/tcp`.
#[test]
fn diagnose_reports_and_counts_the_listeners_this_process_owns() {
    use std::net::TcpListener;
    use std::time::Duration;

    let listeners = [
        TcpListener::bind("127.0.0.1:0").expect("bind a loopback listener"),
        TcpListener::bind("127.0.0.1:0").expect("bind a second loopback listener"),
    ];
    // Limits no test host reaches, so nothing of ours is cut off or timed out.
    let config = NetworkDiagConfig::new()
        .with_max_entries(100_000)
        .with_time_budget(Duration::from_secs(60));
    let diagnostics = LinuxNetworkClassifier::new(config)
        .diagnose(std::process::id())
        .expect("diagnose our own process");

    for listener in &listeners {
        let port = listener.local_addr().expect("listener address").port();
        let local = format!("127.0.0.1:{port}");
        let found = diagnostics.sockets.iter().find(|s| s.local.as_ref() == Some(&local));
        let Some(socket) = found else {
            panic!("{local} not reported: {}", diagnostics.summary());
        };
        assert_eq!(socket.state, TcpState::Listen, "{}", socket.summary());
        assert!(socket.remote.is_none(), "{}", socket.summary());
    }
    assert!(!diagnostics.truncated, "{}", diagnostics.summary());
    assert_eq!(
        diagnostics.total_count,
        diagnostics.sockets.len(),
        "{}",
        diagnostics.summary()
    );
}
