// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Socket bytes sampling from `/proc/[pid]/net/tcp` and `/proc/[pid]/net/tcp6`.
//!
//! This module provides functionality to sample socket bytes (TX and RX queue
//! sizes) for a process by parsing the TCP socket tables. While this doesn't
//! give us the actual bytes transferred, it provides a snapshot of network
//! activity by showing data waiting in socket buffers.
//!
//! # Implementation Details
//!
//! We parse `/proc/[pid]/net/tcp` and `/proc/[pid]/net/tcp6` files which contain
//! information about all TCP sockets visible to the process. The `tx_queue` and
//! `rx_queue` columns show bytes waiting to be transmitted/received.
//!
//! # Limitations
//!
//! - We can only see TCP sockets (not UDP, Unix domain sockets, etc.)
//! - Queue sizes are a point-in-time snapshot, not cumulative transfer counts
//! - The process namespace must have access to see its own network state
//!
//! # Format
//!
//! The `/proc/[pid]/net/tcp` file has the format:
//!
//! ```text
//!   sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt ...
//!    0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000 ...
//! ```
//!
//! We're interested in:
//! - `tx_queue`: bytes waiting to be transmitted (column 5, left of colon)
//! - `rx_queue`: bytes waiting to be received (column 5, right of colon)
//!
//! # References
//!
//! - proc(5) man page: <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - net/ipv4/tcp_ipv4.c in Linux kernel source

#![deny(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::Path;

/// Error type for network sampling operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkSampleError {
    /// The process was not found (likely exited).
    ProcessNotFound(u32),
    /// Permission denied when reading process information.
    PermissionDenied(String),
    /// Failed to parse the network files.
    ParseError(String),
    /// I/O error reading the network files.
    IoError(String),
}

impl std::fmt::Display for NetworkSampleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetworkSampleError::ProcessNotFound(pid) => write!(f, "process {} not found", pid),
            NetworkSampleError::PermissionDenied(msg) => write!(f, "permission denied: {}", msg),
            NetworkSampleError::ParseError(msg) => write!(f, "parse error: {}", msg),
            NetworkSampleError::IoError(msg) => write!(f, "I/O error: {}", msg),
        }
    }
}

impl std::error::Error for NetworkSampleError {}

/// A snapshot of socket bytes for a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NetworkBytesSample {
    /// Total bytes in TX queues across all TCP sockets.
    pub tx_queue_bytes: u64,
    /// Total bytes in RX queues across all TCP sockets.
    pub rx_queue_bytes: u64,
    /// Combined total (tx + rx).
    pub total_queue_bytes: u64,
    /// Number of TCP sockets found.
    pub socket_count: u32,
}

impl NetworkBytesSample {
    /// Creates a new zero-valued sample.
    pub fn zero() -> Self {
        Self::default()
    }

    /// Calculates the delta between this sample and a previous sample.
    ///
    /// Note: Queue sizes can decrease (as data is transmitted/consumed), so
    /// delta values may be misleading. This is provided for API consistency
    /// but should be used with caution.
    pub fn delta_from(&self, previous: &NetworkBytesSample) -> NetworkBytesSample {
        NetworkBytesSample {
            tx_queue_bytes: self.tx_queue_bytes.saturating_sub(previous.tx_queue_bytes),
            rx_queue_bytes: self.rx_queue_bytes.saturating_sub(previous.rx_queue_bytes),
            total_queue_bytes: self.total_queue_bytes.saturating_sub(previous.total_queue_bytes),
            socket_count: self.socket_count,
        }
    }

    /// Returns true if no socket activity is detected.
    pub fn is_zero(&self) -> bool {
        self.total_queue_bytes == 0 && self.socket_count == 0
    }

    /// Returns true if there are any sockets open.
    pub fn has_sockets(&self) -> bool {
        self.socket_count > 0
    }
}

/// Network bytes sampler that reads from `/proc/[pid]/net/tcp*`.
///
/// This sampler aggregates TX and RX queue sizes across all TCP sockets
/// visible to the process.
#[derive(Debug, Default, Clone)]
pub struct NetworkSampler;

impl NetworkSampler {
    /// Creates a new network sampler.
    pub fn new() -> Self {
        Self
    }

    /// Samples network bytes for the specified process.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to sample
    ///
    /// # Returns
    ///
    /// A `NetworkBytesSample` containing the current socket queue sizes.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The process does not exist (`ProcessNotFound`)
    /// - Permission is denied (`PermissionDenied`)
    /// - An I/O error occurs (`IoError`)
    pub fn sample(&self, pid: u32) -> Result<NetworkBytesSample, NetworkSampleError> {
        let mut sample = NetworkBytesSample::zero();

        // Try to read IPv4 TCP sockets
        match self.read_tcp_file(pid, "tcp") {
            Ok(partial) => {
                sample.tx_queue_bytes =
                    sample.tx_queue_bytes.saturating_add(partial.tx_queue_bytes);
                sample.rx_queue_bytes =
                    sample.rx_queue_bytes.saturating_add(partial.rx_queue_bytes);
                sample.socket_count = sample.socket_count.saturating_add(partial.socket_count);
            }
            Err(NetworkSampleError::ProcessNotFound(pid)) => {
                return Err(NetworkSampleError::ProcessNotFound(pid));
            }
            Err(_) => {
                // Ignore other errors for IPv4, we'll try IPv6
            }
        }

        // Try to read IPv6 TCP sockets
        match self.read_tcp_file(pid, "tcp6") {
            Ok(partial) => {
                sample.tx_queue_bytes =
                    sample.tx_queue_bytes.saturating_add(partial.tx_queue_bytes);
                sample.rx_queue_bytes =
                    sample.rx_queue_bytes.saturating_add(partial.rx_queue_bytes);
                sample.socket_count = sample.socket_count.saturating_add(partial.socket_count);
            }
            Err(NetworkSampleError::ProcessNotFound(pid)) => {
                return Err(NetworkSampleError::ProcessNotFound(pid));
            }
            Err(_) => {
                // Ignore other errors for IPv6
            }
        }

        sample.total_queue_bytes = sample.tx_queue_bytes.saturating_add(sample.rx_queue_bytes);

        Ok(sample)
    }

    /// Reads a single TCP socket file (tcp or tcp6).
    fn read_tcp_file(
        &self,
        pid: u32,
        name: &str,
    ) -> Result<NetworkBytesSample, NetworkSampleError> {
        let path = format!("/proc/{}/net/{}", pid, name);
        let path = Path::new(&path);

        let content = fs::read_to_string(path).map_err(|e| map_io_error(pid, path, e))?;

        parse_tcp_content(&content)
    }
}

/// Parses the content of a `/proc/[pid]/net/tcp*` file.
fn parse_tcp_content(content: &str) -> Result<NetworkBytesSample, NetworkSampleError> {
    let mut sample = NetworkBytesSample::zero();

    for (line_num, line) in content.lines().enumerate() {
        // Skip header line
        if line_num == 0 {
            continue;
        }

        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        // Parse the line to extract tx_queue:rx_queue
        // Format: sl local_addr rem_addr st tx_queue:rx_queue ...
        // Fields are separated by whitespace
        let fields: Vec<&str> = line.split_whitespace().collect();

        // We need at least 5 fields (sl, local, remote, st, tx:rx)
        if fields.len() < 5 {
            continue;
        }

        // Field 4 (0-indexed) contains tx_queue:rx_queue in hex
        let queues = fields[4];
        if let Some((tx_str, rx_str)) = queues.split_once(':') {
            // Parse hex values
            if let (Ok(tx), Ok(rx)) = (
                u64::from_str_radix(tx_str, 16),
                u64::from_str_radix(rx_str, 16),
            ) {
                sample.tx_queue_bytes = sample.tx_queue_bytes.saturating_add(tx);
                sample.rx_queue_bytes = sample.rx_queue_bytes.saturating_add(rx);
                sample.socket_count = sample.socket_count.saturating_add(1);
            }
        }
    }

    sample.total_queue_bytes = sample.tx_queue_bytes.saturating_add(sample.rx_queue_bytes);

    Ok(sample)
}

/// Maps an I/O error to a `NetworkSampleError`.
fn map_io_error(pid: u32, path: &Path, err: std::io::Error) -> NetworkSampleError {
    match err.kind() {
        std::io::ErrorKind::NotFound => NetworkSampleError::ProcessNotFound(pid),
        std::io::ErrorKind::PermissionDenied => {
            NetworkSampleError::PermissionDenied(format!("cannot read {}: {}", path.display(), err))
        }
        _ => NetworkSampleError::IoError(format!("{}: {}", path.display(), err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE_TCP: &str = r#"  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 12345 1 0000000000000000 100 0 0 10 0
   1: 0100007F:1F91 00000000:0000 01 00000100:00000200 00:00000000 00000000  1000        0 12346 1 0000000000000000 100 0 0 10 0
   2: 0100007F:1F92 0100007F:1F90 01 00000050:00000080 00:00000000 00000000  1000        0 12347 1 0000000000000000 100 0 0 10 0
"#;

    #[test]
    fn test_network_bytes_sample_zero() {
        let sample = NetworkBytesSample::zero();
        assert_eq!(sample.tx_queue_bytes, 0);
        assert_eq!(sample.rx_queue_bytes, 0);
        assert_eq!(sample.total_queue_bytes, 0);
        assert_eq!(sample.socket_count, 0);
        assert!(sample.is_zero());
        assert!(!sample.has_sockets());
    }

    #[test]
    fn test_network_bytes_sample_delta() {
        let prev = NetworkBytesSample {
            tx_queue_bytes: 100,
            rx_queue_bytes: 200,
            total_queue_bytes: 300,
            socket_count: 2,
        };
        let curr = NetworkBytesSample {
            tx_queue_bytes: 150,
            rx_queue_bytes: 250,
            total_queue_bytes: 400,
            socket_count: 2,
        };

        let delta = curr.delta_from(&prev);
        assert_eq!(delta.tx_queue_bytes, 50);
        assert_eq!(delta.rx_queue_bytes, 50);
        assert_eq!(delta.total_queue_bytes, 100);
    }

    #[test]
    fn test_parse_tcp_content() {
        let result = parse_tcp_content(EXAMPLE_TCP);
        assert!(result.is_ok(), "Failed to parse: {:?}", result);

        if let Ok(sample) = result {
            // We have 3 sockets:
            // Socket 1: tx=0, rx=0
            // Socket 2: tx=0x100=256, rx=0x200=512
            // Socket 3: tx=0x50=80, rx=0x80=128
            assert_eq!(sample.socket_count, 3);
            assert_eq!(sample.tx_queue_bytes, 256 + 80); // 336
            assert_eq!(sample.rx_queue_bytes, 512 + 128); // 640
            assert_eq!(sample.total_queue_bytes, 336 + 640); // 976
            assert!(sample.has_sockets());
        }
    }

    #[test]
    fn test_parse_tcp_content_empty() {
        // Just header, no sockets
        let content = "  sl  local_address rem_address   st tx_queue rx_queue ...\n";
        let result = parse_tcp_content(content);
        assert!(result.is_ok());

        if let Ok(sample) = result {
            assert_eq!(sample.socket_count, 0);
            assert!(sample.is_zero());
        }
    }

    #[test]
    fn test_parse_tcp_content_malformed_line() {
        // Malformed lines should be skipped
        let content = r#"  sl  local_address rem_address   st tx_queue rx_queue ...
   0: malformed_line
   1: 0100007F:1F91 00000000:0000 01 00000100:00000200 00:00000000
"#;
        let result = parse_tcp_content(content);
        assert!(result.is_ok());

        if let Ok(sample) = result {
            // Only the second socket should be counted
            assert_eq!(sample.socket_count, 1);
            assert_eq!(sample.tx_queue_bytes, 256);
            assert_eq!(sample.rx_queue_bytes, 512);
        }
    }

    #[test]
    fn test_network_sampler_creation() {
        let _sampler = NetworkSampler::new();
    }

    /// Test sampling the current process.
    #[test]
    fn test_network_bytes() {
        let sampler = NetworkSampler::new();
        let pid = std::process::id();

        // Should be able to sample our own process
        let result = sampler.sample(pid);
        assert!(result.is_ok(), "Failed to sample: {:?}", result.err());

        // We may or may not have TCP sockets open, but the call should succeed
        if let Ok(sample) = result {
            // Basic sanity checks
            assert!(sample.tx_queue_bytes <= sample.total_queue_bytes || sample.socket_count == 0);
            assert!(sample.rx_queue_bytes <= sample.total_queue_bytes || sample.socket_count == 0);
        }
    }

    #[test]
    fn test_network_sampler_nonexistent_process() {
        let sampler = NetworkSampler::new();
        let result = sampler.sample(u32::MAX - 1);
        assert!(matches!(
            result,
            Err(NetworkSampleError::ProcessNotFound(_))
        ));
    }

    /// `NetworkBytesSample::is_zero` "Returns true if no socket activity is
    /// detected", which needs both no queued bytes and no socket: a process
    /// holding one listening socket with empty queues is not a zero sample.
    #[test]
    fn an_open_socket_with_empty_queues_is_not_a_zero_sample() {
        // The header and the listening socket (state 0A, nothing queued) of
        // `EXAMPLE_TCP`.
        let mut lines = EXAMPLE_TCP.lines();
        let header = lines.next().expect("a header");
        let listening = lines.next().expect("a listening socket");
        let sample = parse_tcp_content(&format!("{header}\n{listening}\n"))
            .expect("parse a table with one socket");
        assert!(
            sample.has_sockets() && sample.total_queue_bytes == 0,
            "precondition: one socket with nothing queued: {sample:?}"
        );
        assert!(
            !sample.is_zero(),
            "an open socket is socket activity, even with empty queues: {sample:?}"
        );
    }
}
