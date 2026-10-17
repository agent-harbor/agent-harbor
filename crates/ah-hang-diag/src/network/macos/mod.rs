// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS socket diagnostics for L3 (anti-halting status M20).
//!
//! `specs/Agent-Anti-Halting.md` § "macOS: libproc FD Enumeration": list the
//! process's descriptors with `proc_pidinfo(PROC_PIDLISTFDS)`, keep the
//! sockets (`PROX_FDTYPE_SOCKET`), and describe each with
//! `proc_pidfdinfo(PROC_PIDFDSOCKETINFO)` — family, protocol, TCP state,
//! both endpoints, and the bytes queued in each direction. `proc_pidfdinfo`
//! has no timeout, so the enumeration is bounded by descriptor count
//! ([`NetworkDiagConfig::max_entries`]) rather than by time, and the overall
//! wall-clock budget is checked between descriptors.
//!
//! What macOS does not expose without private frameworks — retransmission
//! counts, RTT — is left at its "unknown" value (`retransmits: 0`,
//! `rtt_us: None`); the queue sizes partly stand in for it (unacknowledged
//! bytes in a send queue mean the peer is not acknowledging).

use std::time::{Duration, Instant};

use ah_proc_inspect::macos::libproc::{self, MacSocketInfo};
use ah_proc_inspect::{InspectError, SocketDomain};

use super::{
    AddressFamily, NetworkClassifier, NetworkDiagConfig, NetworkDiagError, NetworkDiagnostics,
    Protocol, SocketInfo, TcpState,
};

/// The most descriptors inspected for sockets
/// (`MAX_FDS_TO_INSPECT`, `specs/Agent-Anti-Halting.md`).
pub const MAX_FDS_TO_INSPECT: usize = ah_proc_inspect::macos::MAX_FDS_TO_INSPECT;

/// macOS L3 network classifier over libproc.
#[derive(Debug, Clone)]
pub struct MacosNetworkClassifier {
    config: NetworkDiagConfig,
}

impl Default for MacosNetworkClassifier {
    fn default() -> Self {
        Self::new()
    }
}

impl MacosNetworkClassifier {
    /// A classifier with the default bounds.
    pub fn new() -> Self {
        Self::with_config(NetworkDiagConfig::default())
    }

    /// A classifier with explicit bounds.
    pub fn with_config(config: NetworkDiagConfig) -> Self {
        Self { config }
    }
}

/// Convert a libproc socket to the network module's [`SocketInfo`].
pub fn socket_info_from_macos(socket: &MacSocketInfo) -> SocketInfo {
    let family = match socket.domain {
        SocketDomain::Inet => AddressFamily::Inet,
        SocketDomain::Inet6 => AddressFamily::Inet6,
        SocketDomain::Unix => AddressFamily::Unix,
        SocketDomain::Unknown => AddressFamily::Unknown,
    };
    let protocol = match (socket.domain, socket.protocol) {
        (SocketDomain::Unix, _) => Protocol::Unix,
        (_, 6) => Protocol::Tcp,
        (_, 17) => Protocol::Udp,
        _ => Protocol::Unknown,
    };
    let state = socket.tcp_state_raw.map_or(TcpState::Unknown, TcpState::from_macos_state);
    let mut info = SocketInfo::new(family, protocol)
        .with_state(state)
        .with_queues(socket.recv_queue_bytes, socket.send_queue_bytes);
    info.local = socket.local.clone();
    info.remote = socket.remote.clone();
    info
}

fn map_inspect_error(pid: u32, error: InspectError) -> NetworkDiagError {
    match error {
        InspectError::ProcessNotFound(_) | InspectError::ProcessExited(_) => {
            NetworkDiagError::ProcessNotFound(pid)
        }
        InspectError::PermissionDenied(message) => NetworkDiagError::PermissionDenied(message),
        other => NetworkDiagError::IoError(other.to_string()),
    }
}

impl NetworkClassifier for MacosNetworkClassifier {
    fn diagnose(&self, pid: u32) -> Result<NetworkDiagnostics, NetworkDiagError> {
        let started = Instant::now();
        // Describe at most MAX_FDS_TO_INSPECT descriptors; keep at most
        // `max_entries` sockets.
        let (entries, _total) = libproc::list_fds(pid, MAX_FDS_TO_INSPECT)
            .map_err(|error| map_inspect_error(pid, error))?;
        let mut sockets = Vec::new();
        let mut total_sockets = 0usize;
        for entry in &entries {
            let Some(socket) = entry.socket() else {
                continue;
            };
            total_sockets += 1;
            if sockets.len() >= self.config.max_entries {
                continue;
            }
            if started.elapsed() > self.config.time_budget {
                break;
            }
            let info = socket_info_from_macos(socket);
            if !self.config.include_listen && info.state == TcpState::Listen {
                continue;
            }
            if !self.config.include_time_wait && info.state == TcpState::TimeWait {
                continue;
            }
            sockets.push(info);
        }
        Ok(NetworkDiagnostics::with_truncation(sockets, total_sockets))
    }

    fn max_entries(&self) -> usize {
        self.config.max_entries
    }

    fn time_budget(&self) -> Duration {
        self.config.time_budget
    }

    fn config(&self) -> NetworkDiagConfig {
        self.config.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};

    /// Sockets of a real process are listed with their states and endpoints.
    #[test]
    fn test_socket_enumeration() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let _client = TcpStream::connect(addr).expect("connect");
        let (_server, _) = listener.accept().expect("accept");
        let diagnostics = MacosNetworkClassifier::new()
            .diagnose(std::process::id())
            .expect("diagnose self");
        let ours: Vec<_> = diagnostics
            .sockets
            .iter()
            .filter(|s| {
                s.local.as_deref() == Some(addr.to_string().as_str())
                    || s.remote.as_deref() == Some(addr.to_string().as_str())
            })
            .collect();
        assert!(
            ours.len() >= 3,
            "listener, client and accepted socket: {diagnostics:#?}"
        );
        assert!(
            ours.iter()
                .all(|s| s.protocol == Protocol::Tcp && s.family == AddressFamily::Inet)
        );
    }

    /// TCP states are decoded, and the bytes the peer sent but the process
    /// has not read are reported in the receive queue.
    #[test]
    fn test_socket_state() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let mut client = TcpStream::connect(addr).expect("connect");
        let (server, _) = listener.accept().expect("accept");
        client.write_all(b"0123456789").expect("write");
        let server_local = server.local_addr().expect("server addr").to_string();
        let deadline = Instant::now() + Duration::from_secs(5);
        let accepted = loop {
            let diagnostics = MacosNetworkClassifier::new()
                .diagnose(std::process::id())
                .expect("diagnose self");
            let accepted = diagnostics
                .sockets
                .iter()
                .find(|s| s.local.as_deref() == Some(server_local.as_str()) && s.remote.is_some())
                .cloned();
            if let Some(socket) = accepted.filter(|s| s.recv_queue_bytes == Some(10)) {
                break socket;
            }
            assert!(Instant::now() < deadline, "{diagnostics:#?}");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(accepted.state, TcpState::Established);
        let listening = MacosNetworkClassifier::new()
            .diagnose(std::process::id())
            .expect("diagnose")
            .sockets
            .into_iter()
            .find(|s| s.local.as_deref() == Some(addr.to_string().as_str()) && s.remote.is_none());
        assert_eq!(listening.map(|s| s.state), Some(TcpState::Listen));
        drop(server);
    }

    /// The number of sockets kept is bounded and the truncation is reported.
    #[test]
    fn test_socket_bounded() {
        let listeners: Vec<TcpListener> =
            (0..6).map(|_| TcpListener::bind("127.0.0.1:0").expect("bind")).collect();
        let classifier =
            MacosNetworkClassifier::with_config(NetworkDiagConfig::default().with_max_entries(2));
        let diagnostics = classifier.diagnose(std::process::id()).expect("diagnose");
        assert_eq!(diagnostics.sockets.len(), 2, "{diagnostics:#?}");
        assert!(diagnostics.truncated);
        assert!(diagnostics.total_count >= listeners.len());
    }

    #[test]
    fn a_missing_process_is_not_found() {
        let mut child = std::process::Command::new("/usr/bin/true").spawn().expect("spawn");
        let pid = child.id();
        let _ = child.wait();
        assert!(matches!(
            MacosNetworkClassifier::new().diagnose(pid),
            Err(NetworkDiagError::ProcessNotFound(p)) if p == pid
        ));
    }
}
