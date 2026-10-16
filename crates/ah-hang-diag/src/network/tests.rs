// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for the network diagnosis module.

use super::*;

// =============================================================================
// Test: Socket info serialization round-trip
// =============================================================================

#[test]
fn test_socket_info_serialization() {
    let socket = SocketInfo {
        family: AddressFamily::Inet,
        protocol: Protocol::Tcp,
        state: TcpState::Established,
        local: Some("192.168.1.100:54321".to_string()),
        remote: Some("10.0.0.1:443".to_string()),
        retransmits: 2,
        rtt_us: Some(15000),
        inode: 12345,
        recv_queue_bytes: Some(0),
        send_queue_bytes: None,
    };

    // Serialize to JSON
    let json = serde_json::to_string(&socket);
    assert!(json.is_ok(), "Failed to serialize SocketInfo");

    let json_str = match json {
        Ok(s) => s,
        Err(e) => panic!("Serialization failed: {}", e),
    };

    // Deserialize back
    let deserialized: Result<SocketInfo, _> = serde_json::from_str(&json_str);
    assert!(deserialized.is_ok(), "Failed to deserialize SocketInfo");

    let restored = match deserialized {
        Ok(s) => s,
        Err(e) => panic!("Deserialization failed: {}", e),
    };

    // Verify round-trip equality
    assert_eq!(socket, restored);
}

#[test]
fn test_socket_info_serialization_with_none_fields() {
    let socket = SocketInfo {
        family: AddressFamily::Unix,
        protocol: Protocol::Unix,
        state: TcpState::Unknown,
        local: None,
        remote: None,
        retransmits: 0,
        rtt_us: None,
        inode: 0,
        recv_queue_bytes: None,
        send_queue_bytes: None,
    };

    let json = serde_json::to_string(&socket);
    assert!(json.is_ok());

    let json_str = match json {
        Ok(s) => s,
        Err(e) => panic!("Serialization failed: {}", e),
    };

    let deserialized: Result<SocketInfo, _> = serde_json::from_str(&json_str);
    assert!(deserialized.is_ok());

    let restored = match deserialized {
        Ok(s) => s,
        Err(e) => panic!("Deserialization failed: {}", e),
    };

    assert_eq!(socket, restored);
}

// =============================================================================
// Test: TCP state classification
// =============================================================================

#[test]
fn test_tcp_state_classification() {
    // SYN_SENT indicates network hang
    assert!(TcpState::SynSent.indicates_network_hang());

    // SYN_RECV indicates network hang
    assert!(TcpState::SynRecv.indicates_network_hang());

    // CLOSE_WAIT indicates network hang (application not handling close)
    assert!(TcpState::CloseWait.indicates_network_hang());

    // LAST_ACK indicates network hang
    assert!(TcpState::LastAck.indicates_network_hang());

    // ESTABLISHED does not inherently indicate hang (needs high retransmits)
    assert!(!TcpState::Established.indicates_network_hang());

    // LISTEN does not indicate hang
    assert!(!TcpState::Listen.indicates_network_hang());

    // TIME_WAIT does not indicate hang
    assert!(!TcpState::TimeWait.indicates_network_hang());
}

// =============================================================================
// Test: Bounded enumeration (respects max_entries limit)
// =============================================================================

#[test]
fn test_bounded_enumeration() {
    // Create more sockets than the limit
    let sockets: Vec<SocketInfo> = (0..150)
        .map(|i| {
            SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
                .with_state(TcpState::Established)
                .with_inode(i as u64)
        })
        .collect();

    // Truncate to max_entries (100 by default)
    let max_entries = 100;
    let truncated_sockets: Vec<SocketInfo> = sockets.into_iter().take(max_entries).collect();

    let diagnostics = NetworkDiagnostics::with_truncation(truncated_sockets, 150);

    // Verify truncation was recorded correctly
    assert!(diagnostics.truncated);
    assert_eq!(diagnostics.total_count, 150);
    assert_eq!(diagnostics.sockets.len(), max_entries);
}

#[test]
fn test_bounded_enumeration_no_truncation() {
    // Create fewer sockets than the limit
    let sockets: Vec<SocketInfo> = (0..50)
        .map(|i| {
            SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
                .with_state(TcpState::Established)
                .with_inode(i as u64)
        })
        .collect();

    let diagnostics = NetworkDiagnostics::new(sockets);

    // Verify no truncation
    assert!(!diagnostics.truncated);
    assert_eq!(diagnostics.total_count, 50);
    assert_eq!(diagnostics.sockets.len(), 50);
}

// =============================================================================
// Test: TCP state methods (is_connecting, is_closing, etc.)
// =============================================================================

#[test]
fn test_tcp_state_methods() {
    // is_connecting
    assert!(TcpState::SynSent.is_connecting());
    assert!(TcpState::SynRecv.is_connecting());
    assert!(!TcpState::Established.is_connecting());
    assert!(!TcpState::Listen.is_connecting());

    // is_closing
    assert!(TcpState::FinWait1.is_closing());
    assert!(TcpState::FinWait2.is_closing());
    assert!(TcpState::CloseWait.is_closing());
    assert!(TcpState::Closing.is_closing());
    assert!(TcpState::LastAck.is_closing());
    assert!(TcpState::TimeWait.is_closing());
    assert!(!TcpState::Established.is_closing());
    assert!(!TcpState::Listen.is_closing());

    // is_established
    assert!(TcpState::Established.is_established());
    assert!(!TcpState::SynSent.is_established());
    assert!(!TcpState::Listen.is_established());
    assert!(!TcpState::CloseWait.is_established());

    // is_listening
    assert!(TcpState::Listen.is_listening());
    assert!(!TcpState::Established.is_listening());

    // is_closed
    assert!(TcpState::Close.is_closed());
    assert!(TcpState::TimeWait.is_closed());
    assert!(!TcpState::Established.is_closed());
}

// =============================================================================
// Test: Socket stuck detection
// =============================================================================

#[test]
fn test_socket_stuck_detection() {
    // SYN_SENT with high retransmits = stuck
    let stuck_syn = SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
        .with_state(TcpState::SynSent)
        .with_retransmits(5);
    assert!(stuck_syn.looks_stuck());
    assert!(stuck_syn.has_high_retransmits());

    // ESTABLISHED with high retransmits = stuck
    let stuck_established = SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
        .with_state(TcpState::Established)
        .with_retransmits(8);
    assert!(stuck_established.looks_stuck());

    // SYN_SENT with low retransmits = not stuck (yet)
    let connecting = SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
        .with_state(TcpState::SynSent)
        .with_retransmits(1);
    assert!(!connecting.looks_stuck());
    assert!(!connecting.has_high_retransmits());

    // ESTABLISHED with low retransmits = healthy
    let healthy = SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
        .with_state(TcpState::Established)
        .with_retransmits(0);
    assert!(!healthy.looks_stuck());

    // Very high retransmits = stuck regardless of state
    let severe = SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
        .with_state(TcpState::Established)
        .with_retransmits(15);
    assert!(severe.looks_stuck());

    // UDP socket = never detected as TCP-stuck
    let udp = SocketInfo::new(AddressFamily::Inet, Protocol::Udp).with_retransmits(100); // Even with high value
    assert!(!udp.looks_stuck());
}

// =============================================================================
// Test: High retransmit threshold
// =============================================================================

#[test]
fn test_high_retransmit_threshold() {
    // Threshold is > 3
    let at_threshold = SocketInfo::new(AddressFamily::Inet, Protocol::Tcp).with_retransmits(3);
    assert!(!at_threshold.has_high_retransmits());

    let above_threshold = SocketInfo::new(AddressFamily::Inet, Protocol::Tcp).with_retransmits(4);
    assert!(above_threshold.has_high_retransmits());

    let well_above = SocketInfo::new(AddressFamily::Inet, Protocol::Tcp).with_retransmits(10);
    assert!(well_above.has_high_retransmits());
}

// =============================================================================
// Test: Type enums serialization
// =============================================================================

#[test]
fn test_address_family_serialization() {
    let families = [
        AddressFamily::Inet,
        AddressFamily::Inet6,
        AddressFamily::Unix,
        AddressFamily::Unknown,
    ];

    for family in &families {
        let json = serde_json::to_string(family);
        assert!(json.is_ok());

        let json_str = match json {
            Ok(s) => s,
            Err(_) => continue,
        };

        let restored: Result<AddressFamily, _> = serde_json::from_str(&json_str);
        assert!(restored.is_ok());

        if let Ok(f) = restored {
            assert_eq!(*family, f);
        }
    }
}

#[test]
fn test_protocol_serialization() {
    let protocols = [
        Protocol::Tcp,
        Protocol::Udp,
        Protocol::Unix,
        Protocol::Unknown,
    ];

    for protocol in &protocols {
        let json = serde_json::to_string(protocol);
        assert!(json.is_ok());

        let json_str = match json {
            Ok(s) => s,
            Err(_) => continue,
        };

        let restored: Result<Protocol, _> = serde_json::from_str(&json_str);
        assert!(restored.is_ok());

        if let Ok(p) = restored {
            assert_eq!(*protocol, p);
        }
    }
}

#[test]
fn test_tcp_state_serialization() {
    let states = [
        TcpState::Established,
        TcpState::SynSent,
        TcpState::SynRecv,
        TcpState::FinWait1,
        TcpState::FinWait2,
        TcpState::TimeWait,
        TcpState::Close,
        TcpState::CloseWait,
        TcpState::LastAck,
        TcpState::Listen,
        TcpState::Closing,
        TcpState::Unknown,
    ];

    for state in &states {
        let json = serde_json::to_string(state);
        assert!(json.is_ok());

        let json_str = match json {
            Ok(s) => s,
            Err(_) => continue,
        };

        let restored: Result<TcpState, _> = serde_json::from_str(&json_str);
        assert!(restored.is_ok());

        if let Ok(s) = restored {
            assert_eq!(*state, s);
        }
    }
}

// =============================================================================
// Test: Linux state conversion
// =============================================================================

#[test]
fn test_tcp_state_from_linux() {
    assert_eq!(TcpState::from_linux_state(1), TcpState::Established);
    assert_eq!(TcpState::from_linux_state(2), TcpState::SynSent);
    assert_eq!(TcpState::from_linux_state(3), TcpState::SynRecv);
    assert_eq!(TcpState::from_linux_state(4), TcpState::FinWait1);
    assert_eq!(TcpState::from_linux_state(5), TcpState::FinWait2);
    assert_eq!(TcpState::from_linux_state(6), TcpState::TimeWait);
    assert_eq!(TcpState::from_linux_state(7), TcpState::Close);
    assert_eq!(TcpState::from_linux_state(8), TcpState::CloseWait);
    assert_eq!(TcpState::from_linux_state(9), TcpState::LastAck);
    assert_eq!(TcpState::from_linux_state(10), TcpState::Listen);
    assert_eq!(TcpState::from_linux_state(11), TcpState::Closing);
    assert_eq!(TcpState::from_linux_state(0), TcpState::Unknown);
    assert_eq!(TcpState::from_linux_state(255), TcpState::Unknown);
}

#[test]
fn test_tcp_state_to_linux() {
    assert_eq!(TcpState::Established.to_linux_state(), Some(1));
    assert_eq!(TcpState::SynSent.to_linux_state(), Some(2));
    assert_eq!(TcpState::Listen.to_linux_state(), Some(10));
    assert_eq!(TcpState::Unknown.to_linux_state(), None);
}

// =============================================================================
// Test: NetworkDiagnostics methods
// =============================================================================

#[test]
fn test_network_diagnostics_counts() {
    let sockets = vec![
        SocketInfo::new(AddressFamily::Inet, Protocol::Tcp).with_state(TcpState::Established),
        SocketInfo::new(AddressFamily::Inet, Protocol::Tcp).with_state(TcpState::Listen),
        SocketInfo::new(AddressFamily::Inet, Protocol::Udp),
        SocketInfo::new(AddressFamily::Unix, Protocol::Unix),
        SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
            .with_state(TcpState::SynSent)
            .with_retransmits(5),
    ];

    let diagnostics = NetworkDiagnostics::new(sockets);

    assert_eq!(diagnostics.len(), 5);
    assert_eq!(diagnostics.tcp_count(), 3);
    assert_eq!(diagnostics.udp_count(), 1);
    assert_eq!(diagnostics.unix_count(), 1);
    assert_eq!(diagnostics.listening_count(), 1);
    assert_eq!(diagnostics.established_count(), 1);
    assert_eq!(diagnostics.stuck_count(), 1);
    assert!(diagnostics.has_network_hang());
}

#[test]
fn test_network_diagnostics_empty() {
    let diagnostics = NetworkDiagnostics::empty();

    assert!(diagnostics.is_empty());
    assert_eq!(diagnostics.len(), 0);
    assert_eq!(diagnostics.tcp_count(), 0);
    assert!(!diagnostics.has_network_hang());
}

// =============================================================================
// Test: NetworkDiagConfig
// =============================================================================

#[test]
fn test_network_diag_config_default() {
    let config = NetworkDiagConfig::default();

    assert_eq!(config.max_entries, 100);
    assert_eq!(config.time_budget.as_secs(), 5);
    assert!(config.include_listen);
    assert!(config.include_time_wait);
}

#[test]
fn test_network_diag_config_builders() {
    use std::time::Duration;

    let config = NetworkDiagConfig::new()
        .with_max_entries(50)
        .with_time_budget(Duration::from_secs(10))
        .with_include_listen(false)
        .with_include_time_wait(false);

    assert_eq!(config.max_entries, 50);
    assert_eq!(config.time_budget.as_secs(), 10);
    assert!(!config.include_listen);
    assert!(!config.include_time_wait);
}

#[test]
fn test_network_diag_config_presets() {
    let quick = NetworkDiagConfig::quick();
    assert_eq!(quick.max_entries, 50);
    assert_eq!(quick.time_budget.as_secs(), 2);
    assert!(!quick.include_listen);
    assert!(!quick.include_time_wait);

    let comprehensive = NetworkDiagConfig::comprehensive();
    assert_eq!(comprehensive.max_entries, 500);
    assert_eq!(comprehensive.time_budget.as_secs(), 10);
    assert!(comprehensive.include_listen);
    assert!(comprehensive.include_time_wait);
}

// =============================================================================
// Test: Classification helpers
// =============================================================================

#[test]
fn test_analyze_sockets_empty() {
    let (is_stuck, confidence, _) = classify::analyze_sockets(&[]);
    assert!(!is_stuck);
    assert!((confidence - 1.0).abs() < f64::EPSILON);
}

#[test]
fn test_analyze_sockets_healthy() {
    let sockets = vec![
        SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
            .with_state(TcpState::Established)
            .with_retransmits(0),
        SocketInfo::new(AddressFamily::Inet, Protocol::Tcp).with_state(TcpState::Listen),
    ];

    let (is_stuck, confidence, _) = classify::analyze_sockets(&sockets);
    assert!(!is_stuck);
    assert!(confidence > 0.8);
}

#[test]
fn test_analyze_sockets_stuck() {
    let sockets = vec![
        SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
            .with_state(TcpState::SynSent)
            .with_retransmits(5),
    ];

    let (is_stuck, confidence, description) = classify::analyze_sockets(&sockets);
    assert!(is_stuck);
    assert!(confidence > 0.9);
    assert!(description.contains("SYN_SENT"));
}

#[test]
fn test_assess_severity() {
    // No stuck sockets = healthy
    let healthy =
        vec![SocketInfo::new(AddressFamily::Inet, Protocol::Tcp).with_state(TcpState::Established)];
    assert_eq!(
        classify::assess_severity(&healthy),
        classify::NetworkHealthSeverity::Healthy
    );

    // One stuck socket = warning
    let warning = vec![
        SocketInfo::new(AddressFamily::Inet, Protocol::Tcp).with_state(TcpState::Established),
        SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
            .with_state(TcpState::SynSent)
            .with_retransmits(5),
    ];
    assert_eq!(
        classify::assess_severity(&warning),
        classify::NetworkHealthSeverity::Warning
    );

    // Multiple stuck sockets = critical
    let critical = vec![
        SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
            .with_state(TcpState::SynSent)
            .with_retransmits(5),
        SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
            .with_state(TcpState::SynSent)
            .with_retransmits(6),
    ];
    assert_eq!(
        classify::assess_severity(&critical),
        classify::NetworkHealthSeverity::Critical
    );
}

// =============================================================================
// Test: Error types
// =============================================================================

#[test]
fn test_network_diag_error_display() {
    let err = NetworkDiagError::ProcessNotFound(123);
    assert_eq!(err.to_string(), "process not found: 123");

    let err = NetworkDiagError::PermissionDenied("access denied".to_string());
    assert_eq!(err.to_string(), "permission denied: access denied");

    let err = NetworkDiagError::Timeout;
    assert_eq!(err.to_string(), "network diagnosis timeout exceeded");

    let err = NetworkDiagError::IoError("read failed".to_string());
    assert_eq!(err.to_string(), "I/O error: read failed");

    let err = NetworkDiagError::ParseError("invalid format".to_string());
    assert_eq!(err.to_string(), "parse error: invalid format");

    let err = NetworkDiagError::UnsupportedPlatform;
    assert_eq!(
        err.to_string(),
        "unsupported platform for network diagnosis"
    );
}

#[test]
fn test_network_diag_error_retryable() {
    assert!(!NetworkDiagError::ProcessNotFound(1).is_retryable());
    assert!(!NetworkDiagError::PermissionDenied("".to_string()).is_retryable());
    assert!(NetworkDiagError::Timeout.is_retryable());
    assert!(NetworkDiagError::IoError("".to_string()).is_retryable());
    assert!(!NetworkDiagError::ParseError("".to_string()).is_retryable());
    assert!(!NetworkDiagError::UnsupportedPlatform.is_retryable());
}

#[test]
fn test_network_diag_error_conversion() {
    use crate::DiagError;

    // NetworkDiagError -> DiagError
    let net_err = NetworkDiagError::ProcessNotFound(100);
    let diag_err: DiagError = net_err.into();
    assert!(matches!(diag_err, DiagError::ProcessNotFound(100)));

    // DiagError -> NetworkDiagError
    let diag_err = DiagError::Timeout;
    let net_err: NetworkDiagError = diag_err.into();
    assert!(matches!(net_err, NetworkDiagError::Timeout));
}

// =============================================================================
// Test: SocketInfo helper methods
// =============================================================================

#[test]
fn test_socket_info_type_checks() {
    let tcp = SocketInfo::new(AddressFamily::Inet, Protocol::Tcp);
    assert!(tcp.is_tcp());
    assert!(!tcp.is_udp());
    assert!(!tcp.is_unix());

    let udp = SocketInfo::new(AddressFamily::Inet, Protocol::Udp);
    assert!(!udp.is_tcp());
    assert!(udp.is_udp());
    assert!(!udp.is_unix());

    let unix = SocketInfo::new(AddressFamily::Unix, Protocol::Unix);
    assert!(!unix.is_tcp());
    assert!(!unix.is_udp());
    assert!(unix.is_unix());
}

#[test]
fn test_socket_info_summary() {
    let socket = SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
        .with_state(TcpState::Established)
        .with_local("192.168.1.1:8080")
        .with_remote("10.0.0.1:443")
        .with_retransmits(2)
        .with_rtt_us(15000);

    let summary = socket.summary();
    assert!(summary.contains("IPv4"));
    assert!(summary.contains("TCP"));
    assert!(summary.contains("192.168.1.1:8080"));
    assert!(summary.contains("10.0.0.1:443"));
    assert!(summary.contains("retrans=2"));
}
