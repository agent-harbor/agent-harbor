// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Socket information structure for network diagnostics.
//!
//! This module defines the [`SocketInfo`] struct which represents a single
//! socket with all the information needed for hang diagnosis.

use super::types::{AddressFamily, Protocol, TcpState};
use serde::{Deserialize, Serialize};

/// Threshold for considering a socket to have high retransmits.
///
/// A TCP connection with more than 3 retransmits is likely experiencing
/// network problems (packet loss, congestion, or unreachable host).
///
/// # Reference
///
/// - Linux default tcp_retries1 = 3 (soft error threshold)
/// - Linux default tcp_retries2 = 15 (hard error threshold)
///
/// We use 3 as our threshold because that's when Linux starts reporting
/// soft errors to the application.
pub const HIGH_RETRANSMIT_THRESHOLD: u32 = 3;

/// Information about a single socket for network diagnostics.
///
/// This structure captures all the relevant information about a socket
/// that is needed to diagnose network-related hangs. It is designed to
/// be platform-agnostic, with platform-specific implementations
/// populating the fields from their respective system APIs.
///
/// # Examples
///
/// ```
/// use ah_hang_diag::network::{SocketInfo, AddressFamily, Protocol, TcpState};
///
/// // Create a socket info for a TCP connection stuck in SYN_SENT
/// let socket = SocketInfo {
///     family: AddressFamily::Inet,
///     protocol: Protocol::Tcp,
///     state: TcpState::SynSent,
///     local: Some("192.168.1.100:54321".to_string()),
///     remote: Some("10.0.0.1:443".to_string()),
///     retransmits: 5,
///     rtt_us: None,
///     inode: 12345,
///     recv_queue_bytes: None,
///     send_queue_bytes: None,
/// };
///
/// assert!(socket.looks_stuck());
/// assert!(socket.has_high_retransmits());
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SocketInfo {
    /// The address family (IPv4, IPv6, or Unix).
    pub family: AddressFamily,

    /// The protocol (TCP, UDP, or Unix).
    pub protocol: Protocol,

    /// The TCP state (only meaningful for TCP sockets).
    ///
    /// For non-TCP sockets, this will be [`TcpState::Unknown`].
    pub state: TcpState,

    /// Local address and port (e.g., "192.168.1.1:8080") or Unix socket path.
    ///
    /// Format depends on address family:
    /// - IPv4: "a.b.c.d:port"
    /// - IPv6: "[addr]:port"
    /// - Unix: filesystem path or "@abstract" for abstract namespace
    ///
    /// May be `None` if the address couldn't be determined.
    pub local: Option<String>,

    /// Remote address and port (e.g., "10.0.0.1:443").
    ///
    /// May be `None` for:
    /// - Listening sockets (no remote peer yet)
    /// - UDP sockets that haven't used connect()
    /// - Unix sockets with unbound peer
    pub remote: Option<String>,

    /// TCP retransmission count.
    ///
    /// This is the number of times TCP has retransmitted data on this connection.
    /// High values indicate network problems:
    /// - Packet loss
    /// - Network congestion
    /// - Unreachable host
    ///
    /// For non-TCP sockets, this will be 0.
    pub retransmits: u32,

    /// Round-trip time in microseconds.
    ///
    /// This is the smoothed RTT estimate maintained by TCP.
    /// May be `None` if:
    /// - The connection hasn't exchanged enough data to calculate RTT
    /// - The protocol doesn't support RTT measurement (UDP, Unix)
    /// - The platform doesn't provide this information
    pub rtt_us: Option<u32>,

    /// Socket inode number for process correlation.
    ///
    /// On Linux, this can be used to match sockets to processes by
    /// examining `/proc/[pid]/fd/` symlinks and comparing to the
    /// inode numbers in `/proc/net/*`.
    ///
    /// On other platforms, this may be a different identifier or 0
    /// if not available.
    pub inode: u64,

    /// Bytes waiting in the receive buffer that the process has not read,
    /// when the platform reports it (macOS `soi_rcv.sbi_cc`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recv_queue_bytes: Option<u32>,

    /// Bytes waiting in the send buffer — for TCP, data the peer has not
    /// acknowledged — when the platform reports it (macOS `soi_snd.sbi_cc`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_queue_bytes: Option<u32>,
}

impl SocketInfo {
    /// Creates a new `SocketInfo` with minimal information.
    ///
    /// This is useful for creating socket info when only basic
    /// information is available.
    pub fn new(family: AddressFamily, protocol: Protocol) -> Self {
        Self {
            family,
            protocol,
            state: TcpState::Unknown,
            local: None,
            remote: None,
            retransmits: 0,
            rtt_us: None,
            inode: 0,
            recv_queue_bytes: None,
            send_queue_bytes: None,
        }
    }

    /// Builder method to set the bytes queued in each direction.
    pub fn with_queues(mut self, recv_queue_bytes: u32, send_queue_bytes: u32) -> Self {
        self.recv_queue_bytes = Some(recv_queue_bytes);
        self.send_queue_bytes = Some(send_queue_bytes);
        self
    }

    /// Builder method to set the TCP state.
    pub fn with_state(mut self, state: TcpState) -> Self {
        self.state = state;
        self
    }

    /// Builder method to set the local address.
    pub fn with_local(mut self, local: impl Into<String>) -> Self {
        self.local = Some(local.into());
        self
    }

    /// Builder method to set the remote address.
    pub fn with_remote(mut self, remote: impl Into<String>) -> Self {
        self.remote = Some(remote.into());
        self
    }

    /// Builder method to set the retransmit count.
    pub fn with_retransmits(mut self, retransmits: u32) -> Self {
        self.retransmits = retransmits;
        self
    }

    /// Builder method to set the RTT.
    pub fn with_rtt_us(mut self, rtt_us: u32) -> Self {
        self.rtt_us = Some(rtt_us);
        self
    }

    /// Builder method to set the inode.
    pub fn with_inode(mut self, inode: u64) -> Self {
        self.inode = inode;
        self
    }

    /// Returns true if this socket appears to be stuck.
    ///
    /// A socket is considered stuck if:
    /// - It's a TCP socket in a state that indicates network hang AND has high retransmits
    /// - It's a TCP socket with very high retransmits (regardless of state)
    ///
    /// # Stuck Detection Heuristics
    ///
    /// 1. `SynSent` + high retransmits: Cannot reach remote host
    /// 2. `SynRecv` + high retransmits: Client not completing handshake
    /// 3. `Established` + very high retransmits: Connection stalled
    /// 4. Any state with excessive retransmits (>10): Severe network issues
    ///
    /// # Examples
    ///
    /// ```
    /// use ah_hang_diag::network::{SocketInfo, AddressFamily, Protocol, TcpState};
    ///
    /// let stuck_socket = SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
    ///     .with_state(TcpState::SynSent)
    ///     .with_retransmits(5);
    ///
    /// assert!(stuck_socket.looks_stuck());
    /// ```
    pub fn looks_stuck(&self) -> bool {
        // Non-TCP sockets don't have the same stuck detection
        if self.protocol != Protocol::Tcp {
            return false;
        }

        // Very high retransmits is always a sign of trouble
        const SEVERE_RETRANSMIT_THRESHOLD: u32 = 10;
        if self.retransmits > SEVERE_RETRANSMIT_THRESHOLD {
            return true;
        }

        // Connecting states with high retransmits indicate stuck connection attempts
        if self.state.is_connecting() && self.has_high_retransmits() {
            return true;
        }

        // Established connection with high retransmits indicates stalled connection
        if self.state.is_established() && self.has_high_retransmits() {
            return true;
        }

        // States that inherently indicate problems
        if self.state.indicates_network_hang() && self.has_high_retransmits() {
            return true;
        }

        false
    }

    /// Returns true if this socket has a high retransmit count.
    ///
    /// A retransmit count greater than [`HIGH_RETRANSMIT_THRESHOLD`] (3)
    /// indicates that the TCP stack has had to resend data multiple times,
    /// which suggests network problems.
    ///
    /// # Examples
    ///
    /// ```
    /// use ah_hang_diag::network::{SocketInfo, AddressFamily, Protocol};
    ///
    /// let socket = SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
    ///     .with_retransmits(5);
    ///
    /// assert!(socket.has_high_retransmits());
    ///
    /// let healthy_socket = SocketInfo::new(AddressFamily::Inet, Protocol::Tcp)
    ///     .with_retransmits(1);
    ///
    /// assert!(!healthy_socket.has_high_retransmits());
    /// ```
    pub fn has_high_retransmits(&self) -> bool {
        self.retransmits > HIGH_RETRANSMIT_THRESHOLD
    }

    /// Returns true if this is a TCP socket.
    pub fn is_tcp(&self) -> bool {
        self.protocol == Protocol::Tcp
    }

    /// Returns true if this is a UDP socket.
    pub fn is_udp(&self) -> bool {
        self.protocol == Protocol::Udp
    }

    /// Returns true if this is a Unix domain socket.
    pub fn is_unix(&self) -> bool {
        self.protocol == Protocol::Unix || self.family == AddressFamily::Unix
    }

    /// Returns true if this socket is listening for connections.
    pub fn is_listening(&self) -> bool {
        self.state.is_listening()
    }

    /// Returns true if this socket has an established connection.
    pub fn is_established(&self) -> bool {
        self.state.is_established()
    }

    /// Returns a brief summary of the socket for logging.
    pub fn summary(&self) -> String {
        let local_str = self.local.as_deref().unwrap_or("*");
        let remote_str = self.remote.as_deref().unwrap_or("*");

        if self.protocol == Protocol::Tcp {
            format!(
                "{} {} {} -> {} (retrans={}, rtt={:?}us)",
                self.family.code(),
                self.protocol.code(),
                local_str,
                remote_str,
                self.retransmits,
                self.rtt_us
            )
        } else {
            format!(
                "{} {} {} -> {}",
                self.family.code(),
                self.protocol.code(),
                local_str,
                remote_str
            )
        }
    }
}

impl Default for SocketInfo {
    fn default() -> Self {
        Self {
            family: AddressFamily::Unknown,
            protocol: Protocol::Unknown,
            state: TcpState::Unknown,
            local: None,
            remote: None,
            retransmits: 0,
            rtt_us: None,
            inode: 0,
            recv_queue_bytes: None,
            send_queue_bytes: None,
        }
    }
}
