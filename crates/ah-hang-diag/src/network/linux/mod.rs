// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux-specific network diagnosis implementation.
//!
//! This module provides the [`LinuxNetworkClassifier`] which implements the
//! [`NetworkClassifier`] trait for Linux systems. It uses procfs to enumerate
//! TCP sockets and match them to processes.
//!
//! # Implementation Approach
//!
//! The implementation uses a procfs-based approach:
//!
//! 1. **Socket enumeration**: Parse `/proc/net/tcp` and `/proc/net/tcp6` to
//!    get all TCP sockets on the system with their states and inodes.
//!
//! 2. **Process filtering**: Read `/proc/<pid>/fd/*` symlinks to find which
//!    socket inodes belong to the target process.
//!
//! 3. **Socket matching**: Filter the system-wide socket list to only include
//!    sockets owned by the target process.
//!
//! # Advantages
//!
//! - **No special permissions**: `/proc/net/*` files are world-readable
//! - **Simple implementation**: Standard file I/O, no netlink complexity
//! - **Portable**: Works on any Linux kernel version
//!
//! # Limitations
//!
//! - **No RTT data**: Round-trip time is not available from procfs
//! - **Limited retransmit info**: Only rough approximation available
//! - **System-wide scan**: Must scan all sockets then filter by process
//!
//! For richer data (RTT, precise retransmit counts), the netlink `sock_diag`
//! interface could be used as an enhancement.
//!
//! # References
//!
//! - `/proc/net/tcp` format: <https://www.kernel.org/doc/Documentation/networking/proc_net_tcp.txt>
//! - procfs man page: <https://man7.org/linux/man-pages/man5/proc.5.html>

pub mod inode_map;
pub mod proc_net;

#[cfg(test)]
mod tests;

use crate::network::{
    NetworkClassifier, NetworkDiagConfig, NetworkDiagError, NetworkDiagnostics, SocketInfo,
    TcpState,
};
use std::time::{Duration, Instant};

/// Linux-specific network classifier using procfs.
///
/// This classifier enumerates TCP sockets by parsing `/proc/net/tcp` and
/// `/proc/net/tcp6`, then filters to only include sockets owned by the
/// target process by matching inodes from `/proc/<pid>/fd/*`.
///
/// # Example
///
/// ```ignore
/// use ah_hang_diag::network::linux::LinuxNetworkClassifier;
/// use ah_hang_diag::network::{NetworkClassifier, NetworkDiagConfig};
///
/// let classifier = LinuxNetworkClassifier::new(NetworkDiagConfig::default());
/// let pid = std::process::id();
///
/// match classifier.diagnose(pid) {
///     Ok(diagnostics) => {
///         println!("Found {} sockets", diagnostics.sockets.len());
///         for socket in diagnostics.stuck_sockets() {
///             println!("Stuck: {}", socket.summary());
///         }
///     }
///     Err(e) => eprintln!("Error: {}", e),
/// }
/// ```
#[derive(Debug, Clone)]
pub struct LinuxNetworkClassifier {
    config: NetworkDiagConfig,
}

impl LinuxNetworkClassifier {
    /// Creates a new Linux network classifier with the given configuration.
    pub fn new(config: NetworkDiagConfig) -> Self {
        Self { config }
    }

    /// Creates a new classifier with default configuration.
    pub fn with_defaults() -> Self {
        Self::new(NetworkDiagConfig::default())
    }

    /// Creates a classifier optimized for quick diagnosis.
    pub fn quick() -> Self {
        Self::new(NetworkDiagConfig::quick())
    }

    /// Creates a classifier for comprehensive diagnosis.
    pub fn comprehensive() -> Self {
        Self::new(NetworkDiagConfig::comprehensive())
    }

    /// Internal diagnosis implementation with deadline tracking.
    fn diagnose_with_deadline(
        &self,
        pid: u32,
        deadline: Instant,
    ) -> Result<NetworkDiagnostics, NetworkDiagError> {
        // Step 1: Build the inode set for this process
        let process_inodes = inode_map::build_inode_set(pid, Some(deadline))?;

        if process_inodes.is_empty() {
            // Process has no sockets
            return Ok(NetworkDiagnostics::empty());
        }

        // Step 2: Parse all TCP sockets from /proc/net/tcp and /proc/net/tcp6
        // We read more than we need since we'll filter by process
        // Using a higher internal limit to ensure we don't miss process sockets
        let internal_limit = self.config.max_entries * 10;
        let (all_sockets, _total_system_count) =
            proc_net::parse_all_tcp_sockets(Some(deadline), internal_limit)?;

        // Step 3: Filter to only include sockets owned by this process
        let mut process_sockets: Vec<SocketInfo> = Vec::new();
        let mut total_count = 0;

        for entry in all_sockets {
            // Check if this socket belongs to our process
            if !process_inodes.contains(entry.inode) {
                continue;
            }

            total_count += 1;

            // Apply state filtering from config
            let state = TcpState::from_linux_state(entry.state);

            if !self.config.include_listen && state.is_listening() {
                continue;
            }

            if !self.config.include_time_wait && state == TcpState::TimeWait {
                continue;
            }

            // Add to results if we haven't hit the limit
            if process_sockets.len() < self.config.max_entries {
                process_sockets.push(entry.to_socket_info());
            }
        }

        // Sort sockets to prioritize problematic ones at the front
        // This ensures that if we truncate, we keep the most interesting sockets
        process_sockets.sort_by(|a, b| {
            // Stuck sockets first
            let a_stuck = a.looks_stuck();
            let b_stuck = b.looks_stuck();
            if a_stuck != b_stuck {
                return b_stuck.cmp(&a_stuck); // true > false, so stuck first
            }

            // Then by retransmit count (higher first)
            let a_retrans = a.retransmits;
            let b_retrans = b.retransmits;
            if a_retrans != b_retrans {
                return b_retrans.cmp(&a_retrans);
            }

            // Then by state (connection issues first)
            let a_connecting = a.state.is_connecting();
            let b_connecting = b.state.is_connecting();
            b_connecting.cmp(&a_connecting)
        });

        Ok(NetworkDiagnostics::with_truncation(
            process_sockets,
            total_count,
        ))
    }
}

impl NetworkClassifier for LinuxNetworkClassifier {
    fn diagnose(&self, pid: u32) -> Result<NetworkDiagnostics, NetworkDiagError> {
        let deadline = Instant::now() + self.config.time_budget;
        self.diagnose_with_deadline(pid, deadline)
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

impl Default for LinuxNetworkClassifier {
    fn default() -> Self {
        Self::with_defaults()
    }
}
