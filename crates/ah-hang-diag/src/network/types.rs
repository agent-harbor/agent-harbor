// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core type definitions for network diagnosis.
//!
//! This module defines the fundamental enums used to classify sockets:
//! - [`AddressFamily`]: IPv4, IPv6, or Unix domain sockets
//! - [`Protocol`]: TCP, UDP, or Unix protocols
//! - [`TcpState`]: The TCP state machine states
//!
//! # TCP State Machine
//!
//! The TCP state machine is documented in RFC 793:
//! <https://datatracker.ietf.org/doc/html/rfc793>
//!
//! The states are particularly important for hang diagnosis because certain
//! states (like `SynSent` or `CloseWait`) combined with retransmission counts
//! can indicate network connectivity problems.

use serde::{Deserialize, Serialize};

/// Socket address family indicating the network layer protocol.
///
/// This corresponds to the `AF_*` constants in POSIX socket APIs.
///
/// # Reference
///
/// - POSIX socket address families: <https://pubs.opengroup.org/onlinepubs/9699919799/basedefs/sys_socket.h.html>
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum AddressFamily {
    /// IPv4 address family (AF_INET).
    ///
    /// Uses 32-bit addresses in dotted-decimal notation (e.g., "192.168.1.1").
    Inet,

    /// IPv6 address family (AF_INET6).
    ///
    /// Uses 128-bit addresses in colon-hexadecimal notation (e.g., "::1" or "2001:db8::1").
    Inet6,

    /// Unix domain socket (AF_UNIX / AF_LOCAL).
    ///
    /// Uses filesystem paths or abstract namespace for local inter-process communication.
    Unix,

    /// Unknown or unsupported address family.
    ///
    /// This may occur when encountering platform-specific socket types
    /// (e.g., AF_NETLINK on Linux) that we don't specifically handle.
    #[default]
    Unknown,
}

impl AddressFamily {
    /// Returns a short code for display purposes.
    pub fn code(&self) -> &'static str {
        match self {
            AddressFamily::Inet => "IPv4",
            AddressFamily::Inet6 => "IPv6",
            AddressFamily::Unix => "Unix",
            AddressFamily::Unknown => "????",
        }
    }

    /// Returns true if this is an IP-based address family.
    pub fn is_ip(&self) -> bool {
        matches!(self, AddressFamily::Inet | AddressFamily::Inet6)
    }

    /// Returns true if this is a local (Unix domain) socket.
    pub fn is_local(&self) -> bool {
        matches!(self, AddressFamily::Unix)
    }
}

/// Socket protocol indicating the transport layer protocol.
///
/// This corresponds to the protocol argument in the `socket()` system call.
///
/// # Reference
///
/// - POSIX socket types: <https://pubs.opengroup.org/onlinepubs/9699919799/functions/socket.html>
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Protocol {
    /// Transmission Control Protocol (TCP).
    ///
    /// Connection-oriented, reliable, ordered byte stream.
    /// TCP sockets have a state machine that can indicate hang conditions.
    Tcp,

    /// User Datagram Protocol (UDP).
    ///
    /// Connectionless, unreliable datagrams.
    /// UDP sockets don't have connection states but can still indicate hangs
    /// if a process is waiting for data that never arrives.
    Udp,

    /// Unix domain socket protocol.
    ///
    /// Local IPC mechanism that can be stream-oriented (like TCP) or
    /// datagram-oriented (like UDP).
    Unix,

    /// Unknown or unsupported protocol.
    #[default]
    Unknown,
}

impl Protocol {
    /// Returns a short code for display purposes.
    pub fn code(&self) -> &'static str {
        match self {
            Protocol::Tcp => "TCP",
            Protocol::Udp => "UDP",
            Protocol::Unix => "Unix",
            Protocol::Unknown => "????",
        }
    }

    /// Returns true if this protocol has connection states.
    ///
    /// TCP has a full state machine, while UDP and Unix sockets
    /// (in datagram mode) are connectionless.
    pub fn has_connection_state(&self) -> bool {
        matches!(self, Protocol::Tcp)
    }

    /// Returns true if this is a reliable protocol.
    ///
    /// TCP and Unix stream sockets guarantee delivery order and reliability.
    pub fn is_reliable(&self) -> bool {
        matches!(self, Protocol::Tcp | Protocol::Unix)
    }
}

/// TCP connection states as defined in RFC 793.
///
/// These states are critical for network hang diagnosis. Certain states
/// combined with high retransmit counts strongly indicate network problems:
///
/// - `SynSent` + high retransmits: Cannot reach remote host
/// - `Established` + high retransmits: Connection stalled
/// - `CloseWait` for long periods: Application not reading FIN
///
/// # Reference
///
/// - RFC 793 TCP State Diagram: <https://datatracker.ietf.org/doc/html/rfc793#section-3.2>
/// - Linux TCP states: See `TCP_ESTABLISHED` etc. in `<netinet/tcp.h>`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum TcpState {
    /// Connection established, data transfer in progress.
    ///
    /// This is the normal state for an active connection. A hang in this
    /// state with high retransmits suggests the remote end is unreachable
    /// or the network is congested.
    Established,

    /// SYN sent, waiting for SYN-ACK (client initiating connection).
    ///
    /// Being stuck in this state indicates the remote host is unreachable
    /// or not responding. This is a strong indicator of network hang.
    SynSent,

    /// SYN received, waiting for ACK (server accepting connection).
    ///
    /// A backlog of connections in this state may indicate a SYN flood
    /// attack or a slow client.
    SynRecv,

    /// FIN sent, waiting for ACK and FIN (active close initiated).
    ///
    /// The local side initiated connection closure and is waiting for
    /// the remote end to acknowledge and send its FIN.
    FinWait1,

    /// FIN received, waiting for FIN from remote (active close).
    ///
    /// The local FIN was acknowledged; waiting for the remote's FIN.
    FinWait2,

    /// Both sides have sent FIN, connection is in TIME_WAIT.
    ///
    /// The connection is fully closed but the socket remains in this
    /// state to ensure all packets are drained. Default is 2*MSL (typically
    /// 60 seconds on Linux).
    TimeWait,

    /// Connection is closed (not yet allocated or already freed).
    Close,

    /// Remote FIN received, waiting for local close.
    ///
    /// The remote side closed the connection, but the local application
    /// hasn't called `close()` yet. A socket stuck in this state for a
    /// long time may indicate the application is not properly handling
    /// connection closure.
    CloseWait,

    /// FIN sent and received, waiting for final ACK.
    ///
    /// The last ACK from the remote is expected to complete the closure.
    LastAck,

    /// Socket is listening for incoming connections.
    ///
    /// A server socket in this state is normal. Diagnosing hangs on
    /// listening sockets typically involves checking the accept backlog.
    Listen,

    /// Both sides sent FIN simultaneously.
    ///
    /// A rare state that occurs during simultaneous close.
    Closing,

    /// Unknown or unrecognized state.
    ///
    /// This may occur when parsing state from `/proc` fails or when
    /// encountering platform-specific states.
    #[default]
    Unknown,
}

impl TcpState {
    /// Converts a numeric state value (as found in `/proc/net/tcp`) to a `TcpState`.
    ///
    /// # Linux State Values
    ///
    /// From `<netinet/tcp.h>`:
    /// ```text
    /// TCP_ESTABLISHED = 1
    /// TCP_SYN_SENT    = 2
    /// TCP_SYN_RECV    = 3
    /// TCP_FIN_WAIT1   = 4
    /// TCP_FIN_WAIT2   = 5
    /// TCP_TIME_WAIT   = 6
    /// TCP_CLOSE       = 7
    /// TCP_CLOSE_WAIT  = 8
    /// TCP_LAST_ACK    = 9
    /// TCP_LISTEN      = 10
    /// TCP_CLOSING     = 11
    /// ```
    ///
    /// # Reference
    ///
    /// - Linux kernel source: <https://github.com/torvalds/linux/blob/master/include/net/tcp_states.h>
    pub fn from_linux_state(state: u8) -> Self {
        match state {
            1 => TcpState::Established,
            2 => TcpState::SynSent,
            3 => TcpState::SynRecv,
            4 => TcpState::FinWait1,
            5 => TcpState::FinWait2,
            6 => TcpState::TimeWait,
            7 => TcpState::Close,
            8 => TcpState::CloseWait,
            9 => TcpState::LastAck,
            10 => TcpState::Listen,
            11 => TcpState::Closing,
            _ => TcpState::Unknown,
        }
    }

    /// Converts a macOS `TSI_S_*` TCP state (`tcp_sockinfo::tcpsi_state`,
    /// `<sys/proc_info.h>`, the BSD `TCPS_*` numbering) to a `TcpState`.
    pub fn from_macos_state(state: i32) -> Self {
        match state {
            0 => TcpState::Close,
            1 => TcpState::Listen,
            2 => TcpState::SynSent,
            3 => TcpState::SynRecv,
            4 => TcpState::Established,
            5 => TcpState::CloseWait,
            6 => TcpState::FinWait1,
            7 => TcpState::Closing,
            8 => TcpState::LastAck,
            9 => TcpState::FinWait2,
            10 => TcpState::TimeWait,
            _ => TcpState::Unknown,
        }
    }

    /// Converts this `TcpState` to the Linux numeric representation.
    ///
    /// Returns `None` for `Unknown` state since it has no standard numeric value.
    pub fn to_linux_state(&self) -> Option<u8> {
        match self {
            TcpState::Established => Some(1),
            TcpState::SynSent => Some(2),
            TcpState::SynRecv => Some(3),
            TcpState::FinWait1 => Some(4),
            TcpState::FinWait2 => Some(5),
            TcpState::TimeWait => Some(6),
            TcpState::Close => Some(7),
            TcpState::CloseWait => Some(8),
            TcpState::LastAck => Some(9),
            TcpState::Listen => Some(10),
            TcpState::Closing => Some(11),
            TcpState::Unknown => None,
        }
    }

    /// Returns a human-readable name for this state.
    pub fn name(&self) -> &'static str {
        match self {
            TcpState::Established => "ESTABLISHED",
            TcpState::SynSent => "SYN_SENT",
            TcpState::SynRecv => "SYN_RECV",
            TcpState::FinWait1 => "FIN_WAIT1",
            TcpState::FinWait2 => "FIN_WAIT2",
            TcpState::TimeWait => "TIME_WAIT",
            TcpState::Close => "CLOSE",
            TcpState::CloseWait => "CLOSE_WAIT",
            TcpState::LastAck => "LAST_ACK",
            TcpState::Listen => "LISTEN",
            TcpState::Closing => "CLOSING",
            TcpState::Unknown => "UNKNOWN",
        }
    }

    /// Returns true if this state indicates a potential network hang.
    ///
    /// States that indicate connection problems:
    /// - `SynSent`: Cannot reach remote host
    /// - `SynRecv`: Client not completing handshake (may indicate attack)
    /// - `CloseWait`: Application not handling remote close
    /// - `LastAck`: Final ACK not received
    ///
    /// Note: `Established` with high retransmits also indicates a hang,
    /// but that requires additional context (retransmit count).
    pub fn indicates_network_hang(&self) -> bool {
        matches!(
            self,
            TcpState::SynSent | TcpState::SynRecv | TcpState::CloseWait | TcpState::LastAck
        )
    }

    /// Returns true if this state indicates an ongoing connection attempt.
    ///
    /// This includes states where the TCP handshake is in progress:
    /// - `SynSent`: Client initiated connection, waiting for SYN-ACK
    /// - `SynRecv`: Server received SYN, waiting for final ACK
    pub fn is_connecting(&self) -> bool {
        matches!(self, TcpState::SynSent | TcpState::SynRecv)
    }

    /// Returns true if this state indicates the connection is being closed.
    ///
    /// This includes all states involved in the TCP four-way close handshake:
    /// - `FinWait1`, `FinWait2`: Active close initiated
    /// - `CloseWait`: Passive close, waiting for application
    /// - `Closing`: Simultaneous close
    /// - `LastAck`: Final ACK pending
    /// - `TimeWait`: Lingering after close
    pub fn is_closing(&self) -> bool {
        matches!(
            self,
            TcpState::FinWait1
                | TcpState::FinWait2
                | TcpState::CloseWait
                | TcpState::Closing
                | TcpState::LastAck
                | TcpState::TimeWait
        )
    }

    /// Returns true if this state indicates an established connection.
    ///
    /// Only `Established` returns true; this is the state where
    /// bidirectional data transfer is possible.
    pub fn is_established(&self) -> bool {
        matches!(self, TcpState::Established)
    }

    /// Returns true if this is a listening socket.
    pub fn is_listening(&self) -> bool {
        matches!(self, TcpState::Listen)
    }

    /// Returns true if this connection is fully closed or inactive.
    pub fn is_closed(&self) -> bool {
        matches!(self, TcpState::Close | TcpState::TimeWait)
    }
}

impl std::fmt::Display for TcpState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.name())
    }
}

impl std::fmt::Display for AddressFamily {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.code())
    }
}

impl std::fmt::Display for Protocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.code())
    }
}
