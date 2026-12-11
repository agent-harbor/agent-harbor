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

// =============================================================================
// Helpers for the behaviour tests below
// =============================================================================

/// A TCP/IPv4 socket in `state` that has retransmitted `retransmits` times.
fn tcp_socket(state: TcpState, retransmits: u32) -> SocketInfo {
    SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
        .with_state(state)
        .with_retransmits(retransmits)
}

/// The `key=count` fields of `diagnostics.summary()`, sorted, so a test checks
/// what the summary reports without pinning the order it lists it in.
fn sorted_summary_fields(diagnostics: &NetworkDiagnostics) -> Vec<String> {
    let summary = diagnostics.summary();
    let mut fields: Vec<String> = summary.split(',').map(|f| f.trim().to_owned()).collect();
    fields.sort();
    fields
}

/// A classifier that answers every `diagnose` with the same sockets, or the
/// same error, so the [`NetworkClassifierExt`] helpers can be driven without
/// a live process.
struct CannedClassifier {
    answer: Result<Vec<SocketInfo>, NetworkDiagError>,
}

impl CannedClassifier {
    fn answering(answer: Result<Vec<SocketInfo>, NetworkDiagError>) -> Self {
        Self { answer }
    }
}

impl NetworkClassifier for CannedClassifier {
    fn diagnose(&self, _pid: u32) -> Result<NetworkDiagnostics, NetworkDiagError> {
        self.answer.clone().map(NetworkDiagnostics::new)
    }

    fn max_entries(&self) -> usize {
        100
    }

    fn time_budget(&self) -> std::time::Duration {
        std::time::Duration::from_secs(1)
    }
}

// =============================================================================
// Test: classification traits answer like the inherent methods
// =============================================================================

/// Generic code classifying states through [`TcpStateClassification`] gets the
/// same answers as `TcpState`'s own methods: the trait's methods "are also
/// implemented directly on `TcpState`" and the trait exists "for generic
/// programming patterns" (`network/classify.rs`). In particular a handshake in
/// progress is "an ongoing connection attempt" through the trait too.
#[test]
fn tcp_state_classification_trait_answers_like_the_inherent_methods() {
    fn through_trait<T: TcpStateClassification>(state: &T) -> [bool; 4] {
        [
            state.indicates_network_hang(),
            state.is_connecting(),
            state.is_closing(),
            state.is_established(),
        ]
    }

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
    for state in states {
        let inherent = [
            state.indicates_network_hang(),
            state.is_connecting(),
            state.is_closing(),
            state.is_established(),
        ];
        assert_eq!(through_trait(&state), inherent, "{state}");
    }

    assert!(TcpStateClassification::is_connecting(&TcpState::SynSent));
    assert!(TcpStateClassification::is_connecting(&TcpState::SynRecv));
    assert!(!TcpStateClassification::is_connecting(
        &TcpState::Established
    ));
}

/// [`ClassificationHelpers`] flags exactly the sockets `SocketInfo` itself
/// flags: its `looks_stuck` defers to `SocketInfo::looks_stuck` "for the full
/// detection logic" (`network/classify.rs`), so generic code sees a `SYN_SENT`
/// socket with 5 retransmits as stuck and a quiet connection as healthy.
#[test]
fn classification_helpers_trait_flags_the_same_sockets_as_socket_info() {
    fn through_trait<T: ClassificationHelpers>(socket: &T) -> (bool, bool) {
        (socket.looks_stuck(), socket.has_high_retransmits())
    }

    let stuck = tcp_socket(TcpState::SynSent, 5);
    let quiet = tcp_socket(TcpState::Established, 1);
    assert_eq!(through_trait(&stuck), (true, true));
    assert_eq!(through_trait(&quiet), (false, false));
}

// =============================================================================
// Test: socket analysis and severity
// =============================================================================

/// `analyze_sockets` is more confident the more sockets corroborate a hang: it
/// calculates "confidence based on evidence strength" (`network/classify.rs`),
/// so two stalled `ESTABLISHED` connections (high retransmits, no `SYN_SENT`)
/// weigh more than one, and its description counts the stuck sockets.
#[test]
fn analyze_sockets_is_more_confident_when_more_sockets_are_stuck() {
    let stalled = tcp_socket(TcpState::Established, 8);
    let healthy = tcp_socket(TcpState::Established, 0);
    let one = [stalled.clone(), healthy.clone()];
    let two = [stalled.clone(), stalled, healthy];

    let (one_stuck, one_confidence, one_description) = classify::analyze_sockets(&one);
    let (two_stuck, two_confidence, two_description) = classify::analyze_sockets(&two);

    assert!(one_stuck, "{one_description}");
    assert!(two_stuck, "{two_description}");
    assert!(
        two_confidence > one_confidence,
        "two stuck sockets ({two_confidence}) must outweigh one ({one_confidence})"
    );
    assert!((0.0..=1.0).contains(&one_confidence));
    assert!((0.0..=1.0).contains(&two_confidence));
    assert!(
        one_description.starts_with("1 of 2 sockets"),
        "{one_description}"
    );
    assert!(
        two_description.starts_with("2 of 3 sockets"),
        "{two_description}"
    );
}

/// `assess_severity` keeps a small minority of stuck sockets at `Warning` and
/// calls a larger share `Critical`: a "single stuck socket, or less than 10% of
/// sockets stuck" is a warning, while `Critical` means "multiple sockets are
/// stuck; network issues likely" (`network/classify.rs`).
#[test]
fn assess_severity_warns_under_ten_percent_stuck_and_is_critical_from_there() {
    fn with_stuck(stuck: usize, total: usize) -> Vec<SocketInfo> {
        let mut sockets = vec![tcp_socket(TcpState::SynSent, 5); stuck];
        sockets.resize(total, tcp_socket(TcpState::Established, 0));
        sockets
    }

    // 2 of 30 stuck (under 10%): a warning.
    assert_eq!(
        classify::assess_severity(&with_stuck(2, 30)),
        classify::NetworkHealthSeverity::Warning
    );
    // 5 of 20 stuck (25%): critical.
    assert_eq!(
        classify::assess_severity(&with_stuck(5, 20)),
        classify::NetworkHealthSeverity::Critical
    );
    // 2 of 20 is exactly 10%, which is not "less than 10%".
    assert_eq!(
        classify::assess_severity(&with_stuck(2, 20)),
        classify::NetworkHealthSeverity::Critical
    );
}

// =============================================================================
// Test: diagnostics counts and summary
// =============================================================================

/// `listening_count` counts every `LISTEN` socket in the result and nothing
/// else ("Returns the number of listening sockets", `network/diagnostics.rs`):
/// two listeners count two, and a result without one counts zero.
#[test]
fn listening_count_counts_every_listening_socket_and_nothing_else() {
    let listener = tcp_socket(TcpState::Listen, 0);
    let peer = tcp_socket(TcpState::Established, 0);

    let two = NetworkDiagnostics::new(vec![listener.clone(), peer.clone(), listener]);
    assert_eq!(two.listening_count(), 2);
    let none = NetworkDiagnostics::new(vec![peer]);
    assert_eq!(none.listening_count(), 0);
}

/// A diagnostics summary reports the total, the count of each socket kind that
/// is present and the stuck count when sockets are stuck, and leaves out what
/// is absent, so a result with no UDP socket and nothing stuck never reads
/// `udp=0` or `stuck=0`; a truncated result also says how many sockets it shows
/// (`NetworkDiagnostics::summary`: "a summary string for logging").
#[test]
fn diagnostics_summary_reports_what_is_present_and_omits_what_is_absent() {
    let sockets = vec![
        tcp_socket(TcpState::Established, 0),
        tcp_socket(TcpState::Listen, 0),
        SocketInfo::new(AddressFamily::Unix, Protocol::Unix),
    ];
    let healthy = NetworkDiagnostics::new(sockets);
    let healthy_fields = ["tcp=2", "total=3", "unix=1"];
    assert_eq!(sorted_summary_fields(&healthy), healthy_fields);

    let shown = vec![
        tcp_socket(TcpState::SynSent, 5),
        SocketInfo::new(AddressFamily::Inet, Protocol::Udp),
    ];
    let truncated = NetworkDiagnostics::with_truncation(shown, 5);
    let truncated_fields = ["shown=2", "stuck=1", "tcp=1", "total=5", "udp=1"];
    assert_eq!(sorted_summary_fields(&truncated), truncated_fields);
}

// =============================================================================
// Test: classifier extension helpers
// =============================================================================

/// `has_stuck_sockets` answers from the diagnosis: "`Ok(true)` if stuck sockets
/// are found, `Ok(false)` if not, or an error if diagnosis fails", and
/// `diagnose_stuck` keeps only the stuck sockets (`network/traits.rs`).
#[test]
fn classifier_ext_reports_stuck_sockets_only_when_the_diagnosis_has_them() {
    let sockets = vec![
        tcp_socket(TcpState::Established, 0),
        tcp_socket(TcpState::Listen, 0),
    ];
    let healthy = CannedClassifier::answering(Ok(sockets));
    assert_eq!(healthy.has_stuck_sockets(7), Ok(false));
    assert_eq!(healthy.diagnose_stuck(7), Ok(Vec::new()));

    let stuck = tcp_socket(TcpState::SynSent, 5);
    let mixed = vec![stuck.clone(), tcp_socket(TcpState::Established, 0)];
    let troubled = CannedClassifier::answering(Ok(mixed));
    assert_eq!(troubled.has_stuck_sockets(7), Ok(true));
    assert_eq!(troubled.diagnose_stuck(7), Ok(vec![stuck]));

    let gone = CannedClassifier::answering(Err(NetworkDiagError::ProcessNotFound(7)));
    assert_eq!(
        gone.has_stuck_sockets(7),
        Err(NetworkDiagError::ProcessNotFound(7))
    );
}

// =============================================================================
// Test: error conversion
// =============================================================================

/// Converting an I/O error keeps what went wrong: `NotFound` becomes an
/// `IoError` whose message still says "not found" (the conversion cannot tell
/// a vanished process from a missing file, so it leaves that to the caller,
/// `network/error.rs`), `PermissionDenied` stays a permission error, and any
/// other kind becomes an `IoError` carrying the original message.
#[test]
fn io_errors_convert_to_network_errors_that_keep_their_kind() {
    use std::io::{Error, ErrorKind};

    let missing = NetworkDiagError::from(Error::new(ErrorKind::NotFound, "/proc/42/fd"));
    let NetworkDiagError::IoError(message) = &missing else {
        panic!("a NotFound I/O error must convert to IoError, got {missing:?}");
    };
    assert!(message.contains("not found"), "{message}");
    assert!(message.contains("/proc/42/fd"), "{message}");

    let denied = Error::new(ErrorKind::PermissionDenied, "/proc/42/fd");
    assert_eq!(
        NetworkDiagError::from(denied),
        NetworkDiagError::PermissionDenied("/proc/42/fd".to_owned())
    );

    let interrupted = Error::new(ErrorKind::Interrupted, "read cut short");
    assert_eq!(
        NetworkDiagError::from(interrupted),
        NetworkDiagError::IoError("read cut short".to_owned())
    );
}

// =============================================================================
// Test: address family, protocol and TCP state vocabulary
// =============================================================================

/// Only a Unix-domain family is "a local (Unix domain) socket" and only the IP
/// families are IP; only TCP and Unix streams are reliable ("TCP and Unix
/// stream sockets guarantee delivery order and reliability"), and only TCP has
/// connection states (`network/types.rs`).
#[test]
fn address_family_and_protocol_predicates_hold_only_for_their_kinds() {
    let families = [
        (AddressFamily::Inet, false, true),
        (AddressFamily::Inet6, false, true),
        (AddressFamily::Unix, true, false),
        (AddressFamily::Unknown, false, false),
    ];
    for (family, local, ip) in families {
        assert_eq!(family.is_local(), local, "{family}");
        assert_eq!(family.is_ip(), ip, "{family}");
    }

    let protocols = [
        (Protocol::Tcp, true, true),
        (Protocol::Udp, false, false),
        (Protocol::Unix, true, false),
        (Protocol::Unknown, false, false),
    ];
    for (protocol, reliable, stateful) in protocols {
        assert_eq!(protocol.is_reliable(), reliable, "{protocol}");
        assert_eq!(protocol.has_connection_state(), stateful, "{protocol}");
    }
}

/// `TcpState::from_macos_state` decodes each BSD `TCPS_*` / `TSI_S_*` value
/// (`<netinet/tcp_fsm.h>`, `<sys/proc_info.h>`: 0 `CLOSED` through 10
/// `TIME_WAIT`) to its state, and anything else to `Unknown`
/// (`network/types.rs`).
#[test]
fn from_macos_state_decodes_the_bsd_tcp_state_numbering() {
    let bsd_states = [
        (0, TcpState::Close),
        (1, TcpState::Listen),
        (2, TcpState::SynSent),
        (3, TcpState::SynRecv),
        (4, TcpState::Established),
        (5, TcpState::CloseWait),
        (6, TcpState::FinWait1),
        (7, TcpState::Closing),
        (8, TcpState::LastAck),
        (9, TcpState::FinWait2),
        (10, TcpState::TimeWait),
    ];
    for (value, state) in bsd_states {
        assert_eq!(TcpState::from_macos_state(value), state, "{value}");
    }
    for value in [-1, 11, i32::MAX] {
        assert_eq!(
            TcpState::from_macos_state(value),
            TcpState::Unknown,
            "{value}"
        );
    }
}

/// Each state's name is the kernel's `TCP_*` state name without the prefix
/// (`include/net/tcp_states.h`, the numbering `from_linux_state` documents),
/// or `UNKNOWN`, and `Display` prints the same name: L3 evidence such as "…
/// retransmits in SYN_SENT" is built from it (`TcpState::name`, "a
/// human-readable name for this state").
#[test]
fn tcp_state_names_are_the_kernel_state_names() {
    let names = [
        (TcpState::Established, "ESTABLISHED"),
        (TcpState::SynSent, "SYN_SENT"),
        (TcpState::SynRecv, "SYN_RECV"),
        (TcpState::FinWait1, "FIN_WAIT1"),
        (TcpState::FinWait2, "FIN_WAIT2"),
        (TcpState::TimeWait, "TIME_WAIT"),
        (TcpState::Close, "CLOSE"),
        (TcpState::CloseWait, "CLOSE_WAIT"),
        (TcpState::LastAck, "LAST_ACK"),
        (TcpState::Listen, "LISTEN"),
        (TcpState::Closing, "CLOSING"),
        (TcpState::Unknown, "UNKNOWN"),
    ];
    for (state, name) in names {
        assert_eq!(state.name(), name);
        assert_eq!(state.to_string(), name);
    }
}
