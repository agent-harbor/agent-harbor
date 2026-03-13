// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Classification helpers for network hang detection.
//!
//! This module provides traits and utilities for classifying network
//! socket states and detecting potential hang conditions.

use super::types::TcpState;

/// Extension trait for TCP state classification.
///
/// This trait provides classification methods as an extension to
/// [`TcpState`]. The methods are also implemented directly on `TcpState`,
/// but this trait allows for generic programming patterns.
///
/// # Examples
///
/// ```
/// use ah_hang_diag::network::{TcpState, TcpStateClassification};
///
/// fn check_state<T: TcpStateClassification>(state: T) -> bool {
///     state.indicates_network_hang()
/// }
///
/// assert!(check_state(TcpState::SynSent));
/// assert!(!check_state(TcpState::Established));
/// ```
pub trait TcpStateClassification {
    /// Returns true if this state indicates a potential network hang.
    ///
    /// States that indicate network problems:
    /// - `SynSent`: Cannot reach remote host
    /// - `SynRecv`: Client not completing handshake
    /// - `CloseWait`: Application not handling remote close
    /// - `LastAck`: Final ACK not received
    fn indicates_network_hang(&self) -> bool;

    /// Returns true if this state indicates an ongoing connection attempt.
    fn is_connecting(&self) -> bool;

    /// Returns true if this state indicates the connection is being closed.
    fn is_closing(&self) -> bool;

    /// Returns true if this state indicates an established connection.
    fn is_established(&self) -> bool;
}

impl TcpStateClassification for TcpState {
    fn indicates_network_hang(&self) -> bool {
        TcpState::indicates_network_hang(self)
    }

    fn is_connecting(&self) -> bool {
        TcpState::is_connecting(self)
    }

    fn is_closing(&self) -> bool {
        TcpState::is_closing(self)
    }

    fn is_established(&self) -> bool {
        TcpState::is_established(self)
    }
}

/// Trait for socket classification helpers.
///
/// This trait provides classification methods that can be applied to
/// socket-like types. The primary implementation is for [`SocketInfo`],
/// but this trait allows for generic programming patterns and testing.
///
/// # Examples
///
/// ```
/// use ah_hang_diag::network::{SocketInfo, AddressFamily, Protocol, TcpState, ClassificationHelpers};
///
/// let socket = SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
///     .with_state(TcpState::SynSent)
///     .with_retransmits(5);
///
/// assert!(socket.looks_stuck());
/// assert!(socket.has_high_retransmits());
/// ```
pub trait ClassificationHelpers {
    /// Returns true if this socket appears to be stuck.
    ///
    /// A socket is considered stuck based on a combination of its
    /// TCP state and retransmission count. See [`SocketInfo::looks_stuck`]
    /// for the full detection logic.
    fn looks_stuck(&self) -> bool;

    /// Returns true if this socket has a high retransmit count.
    ///
    /// A retransmit count greater than 3 indicates network problems
    /// (packet loss, congestion, or unreachable host).
    fn has_high_retransmits(&self) -> bool;
}

impl ClassificationHelpers for super::SocketInfo {
    fn looks_stuck(&self) -> bool {
        super::SocketInfo::looks_stuck(self)
    }

    fn has_high_retransmits(&self) -> bool {
        super::SocketInfo::has_high_retransmits(self)
    }
}

/// Analyzes a collection of sockets to determine overall network health.
///
/// This function examines the socket states and returns a classification
/// of the network situation.
///
/// # Arguments
///
/// * `sockets` - A slice of sockets to analyze
///
/// # Returns
///
/// A tuple of `(is_stuck, confidence, description)` where:
/// - `is_stuck`: Whether network issues are detected
/// - `confidence`: Confidence level (0.0 to 1.0)
/// - `description`: Human-readable description of the finding
///
/// # Examples
///
/// ```
/// use ah_hang_diag::network::{SocketInfo, AddressFamily, Protocol, TcpState, classify::analyze_sockets};
///
/// let sockets = vec![
///     SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
///         .with_state(TcpState::SynSent)
///         .with_retransmits(5),
/// ];
///
/// let (is_stuck, confidence, description) = analyze_sockets(&sockets);
/// assert!(is_stuck);
/// assert!(confidence > 0.8);
/// ```
pub fn analyze_sockets(sockets: &[super::SocketInfo]) -> (bool, f64, String) {
    if sockets.is_empty() {
        return (false, 1.0, "No sockets to analyze".to_string());
    }

    let stuck_count = sockets.iter().filter(|s| s.looks_stuck()).count();
    let total_count = sockets.len();

    if stuck_count == 0 {
        return (
            false,
            0.9,
            format!("All {} sockets appear healthy", total_count),
        );
    }

    // Calculate confidence based on evidence strength
    let high_retransmit_count = sockets.iter().filter(|s| s.has_high_retransmits()).count();
    let syn_sent_count = sockets.iter().filter(|s| s.state == TcpState::SynSent).count();

    // Strong evidence: multiple SYN_SENT with high retransmits
    let confidence = if syn_sent_count > 0 && high_retransmit_count > 0 {
        0.95
    } else if stuck_count > 1 {
        0.9
    } else if high_retransmit_count > 0 {
        0.85
    } else {
        0.7
    };

    let description = if syn_sent_count > 0 {
        format!(
            "{} of {} sockets stuck in SYN_SENT (connection attempts failing)",
            syn_sent_count, total_count
        )
    } else {
        format!(
            "{} of {} sockets appear stuck (high retransmits or problematic states)",
            stuck_count, total_count
        )
    };

    (true, confidence, description)
}

/// Categorizes the severity of network issues based on socket analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkHealthSeverity {
    /// All sockets are healthy.
    Healthy,
    /// Some sockets show signs of issues but not critical.
    Warning,
    /// Multiple sockets are stuck; network issues likely.
    Critical,
}

/// Determines the severity of network issues.
///
/// # Arguments
///
/// * `sockets` - A slice of sockets to analyze
///
/// # Returns
///
/// The severity level based on socket analysis.
pub fn assess_severity(sockets: &[super::SocketInfo]) -> NetworkHealthSeverity {
    let stuck_count = sockets.iter().filter(|s| s.looks_stuck()).count();
    let total_count = sockets.len();

    if stuck_count == 0 {
        NetworkHealthSeverity::Healthy
    } else if stuck_count == 1 || (total_count > 10 && stuck_count * 10 < total_count) {
        // Single stuck socket, or less than 10% of sockets stuck
        NetworkHealthSeverity::Warning
    } else {
        NetworkHealthSeverity::Critical
    }
}
