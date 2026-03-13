// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Network diagnostics result structure.
//!
//! This module defines the [`NetworkDiagnostics`] struct which aggregates
//! socket information for a process and provides summary statistics.

use super::socket_info::SocketInfo;
use super::types::TcpState;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// Aggregated network diagnostics for a process.
///
/// This structure contains all the socket information gathered during
/// network diagnosis, along with metadata about the collection process.
///
/// # Truncation
///
/// When a process has many sockets, the collection may be truncated
/// to respect the `max_entries` configuration. The `truncated` field
/// indicates whether truncation occurred, and `total_count` gives
/// the actual number of sockets before truncation.
///
/// # Examples
///
/// ```
/// use ah_hang_diag::network::{NetworkDiagnostics, SocketInfo, AddressFamily, Protocol, TcpState};
///
/// let socket = SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
///     .with_state(TcpState::Established)
///     .with_retransmits(0);
///
/// let diagnostics = NetworkDiagnostics::new(vec![socket]);
///
/// assert_eq!(diagnostics.sockets.len(), 1);
/// assert!(!diagnostics.truncated);
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkDiagnostics {
    /// List of socket information gathered from the process.
    ///
    /// This may be truncated if the process has more sockets than
    /// `max_entries` in the configuration.
    pub sockets: Vec<SocketInfo>,

    /// Total number of sockets found before truncation.
    ///
    /// This is always >= `sockets.len()`. When `truncated` is true,
    /// `total_count > sockets.len()`.
    pub total_count: usize,

    /// True if the socket list was truncated due to `max_entries` limit.
    pub truncated: bool,

    /// Unix timestamp in milliseconds when the diagnostics were collected.
    pub timestamp: u64,
}

impl NetworkDiagnostics {
    /// Creates a new `NetworkDiagnostics` from a list of sockets.
    ///
    /// The timestamp is set to the current time.
    pub fn new(sockets: Vec<SocketInfo>) -> Self {
        let len = sockets.len();
        Self {
            sockets,
            total_count: len,
            truncated: false,
            timestamp: current_timestamp_ms(),
        }
    }

    /// Creates a new `NetworkDiagnostics` with truncation information.
    ///
    /// Use this when the socket collection was limited by `max_entries`.
    ///
    /// # Arguments
    ///
    /// * `sockets` - The (possibly truncated) list of sockets
    /// * `total_count` - The total number of sockets found (before truncation)
    pub fn with_truncation(sockets: Vec<SocketInfo>, total_count: usize) -> Self {
        let truncated = total_count > sockets.len();
        Self {
            sockets,
            total_count,
            truncated,
            timestamp: current_timestamp_ms(),
        }
    }

    /// Creates an empty diagnostics result.
    pub fn empty() -> Self {
        Self {
            sockets: Vec::new(),
            total_count: 0,
            truncated: false,
            timestamp: current_timestamp_ms(),
        }
    }

    /// Returns the number of sockets in the result (may be truncated).
    pub fn len(&self) -> usize {
        self.sockets.len()
    }

    /// Returns true if no sockets were found.
    pub fn is_empty(&self) -> bool {
        self.sockets.is_empty()
    }

    /// Returns the number of sockets that appear stuck.
    pub fn stuck_count(&self) -> usize {
        self.sockets.iter().filter(|s| s.looks_stuck()).count()
    }

    /// Returns all sockets that appear stuck.
    pub fn stuck_sockets(&self) -> Vec<&SocketInfo> {
        self.sockets.iter().filter(|s| s.looks_stuck()).collect()
    }

    /// Returns the number of TCP sockets.
    pub fn tcp_count(&self) -> usize {
        self.sockets.iter().filter(|s| s.is_tcp()).count()
    }

    /// Returns the number of UDP sockets.
    pub fn udp_count(&self) -> usize {
        self.sockets.iter().filter(|s| s.is_udp()).count()
    }

    /// Returns the number of Unix sockets.
    pub fn unix_count(&self) -> usize {
        self.sockets.iter().filter(|s| s.is_unix()).count()
    }

    /// Returns the number of listening sockets.
    pub fn listening_count(&self) -> usize {
        self.sockets.iter().filter(|s| s.is_listening()).count()
    }

    /// Returns the number of established connections.
    pub fn established_count(&self) -> usize {
        self.sockets.iter().filter(|s| s.is_established()).count()
    }

    /// Returns sockets with high retransmit counts.
    pub fn high_retransmit_sockets(&self) -> Vec<&SocketInfo> {
        self.sockets.iter().filter(|s| s.has_high_retransmits()).collect()
    }

    /// Returns sockets in a specific TCP state.
    pub fn sockets_in_state(&self, state: TcpState) -> Vec<&SocketInfo> {
        self.sockets.iter().filter(|s| s.state == state).collect()
    }

    /// Returns sockets attempting to connect (SYN_SENT or SYN_RECV).
    pub fn connecting_sockets(&self) -> Vec<&SocketInfo> {
        self.sockets.iter().filter(|s| s.state.is_connecting()).collect()
    }

    /// Returns sockets in closing states.
    pub fn closing_sockets(&self) -> Vec<&SocketInfo> {
        self.sockets.iter().filter(|s| s.state.is_closing()).collect()
    }

    /// Returns true if any socket indicates a network hang.
    pub fn has_network_hang(&self) -> bool {
        self.stuck_count() > 0
    }

    /// Returns a summary string for logging.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();

        parts.push(format!("total={}", self.total_count));

        if self.truncated {
            parts.push(format!("shown={}", self.sockets.len()));
        }

        let tcp = self.tcp_count();
        let udp = self.udp_count();
        let unix = self.unix_count();

        if tcp > 0 {
            parts.push(format!("tcp={}", tcp));
        }
        if udp > 0 {
            parts.push(format!("udp={}", udp));
        }
        if unix > 0 {
            parts.push(format!("unix={}", unix));
        }

        let stuck = self.stuck_count();
        if stuck > 0 {
            parts.push(format!("stuck={}", stuck));
        }

        parts.join(", ")
    }
}

impl Default for NetworkDiagnostics {
    fn default() -> Self {
        Self::empty()
    }
}

/// Gets the current Unix timestamp in milliseconds.
fn current_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
