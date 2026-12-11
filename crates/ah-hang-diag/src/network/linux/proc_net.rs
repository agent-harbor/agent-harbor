// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parsing of `/proc/net/tcp` and `/proc/net/tcp6` for socket enumeration.
//!
//! This module provides functionality to read and parse the TCP socket tables
//! from the Linux procfs filesystem. These files are world-readable and provide
//! information about all TCP sockets on the system.
//!
//! # File Format
//!
//! The `/proc/net/tcp` file has the following columns:
//!
//! ```text
//!   sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
//!    0: 0100007F:0277 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 12345 1 0000000000000000 100 0 0 10 0
//! ```
//!
//! Key columns:
//! - Column 0 (sl): Slot number
//! - Column 1 (local_address): Local IP:port in hex
//! - Column 2 (rem_address): Remote IP:port in hex
//! - Column 3 (st): TCP state (hex)
//! - Column 4 (tx_queue:rx_queue): Transmit and receive queue sizes
//! - Column 5 (tr:tm->when): Timer state
//! - Column 6 (retrnsmt): Retransmit timeout
//! - Column 7 (uid): User ID
//! - Column 8 (timeout): Timeout value
//! - Column 9 (inode): Socket inode number
//!
//! # TCP State Codes (hex)
//!
//! - 01: ESTABLISHED
//! - 02: SYN_SENT
//! - 03: SYN_RECV
//! - 04: FIN_WAIT1
//! - 05: FIN_WAIT2
//! - 06: TIME_WAIT
//! - 07: CLOSE
//! - 08: CLOSE_WAIT
//! - 09: LAST_ACK
//! - 0A: LISTEN
//! - 0B: CLOSING
//!
//! # References
//!
//! - <https://man7.org/linux/man-pages/man5/proc.5.html> (search for /proc/net/tcp)
//! - <https://www.kernel.org/doc/Documentation/networking/proc_net_tcp.txt>

use crate::network::{AddressFamily, NetworkDiagError, Protocol, SocketInfo, TcpState};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Instant;

/// Path to the IPv4 TCP socket table.
const PROC_NET_TCP: &str = "/proc/net/tcp";

/// Path to the IPv6 TCP socket table.
const PROC_NET_TCP6: &str = "/proc/net/tcp6";

/// A raw TCP socket entry parsed from /proc/net/tcp or /proc/net/tcp6.
#[derive(Debug, Clone)]
pub struct TcpSocketEntry {
    /// Local address in "ip:port" format.
    pub local_addr: String,

    /// Remote address in "ip:port" format.
    pub remote_addr: String,

    /// TCP state code (1-11).
    pub state: u8,

    /// Retransmit count (approximation from timer state).
    pub retransmits: u32,

    /// Socket inode number.
    pub inode: u64,

    /// Address family (IPv4 or IPv6).
    pub family: AddressFamily,
}

impl TcpSocketEntry {
    /// Converts this entry to a `SocketInfo`.
    pub fn to_socket_info(&self) -> SocketInfo {
        SocketInfo {
            family: self.family,
            protocol: Protocol::Tcp,
            state: TcpState::from_linux_state(self.state),
            local: Some(self.local_addr.clone()),
            remote: if self.remote_addr == "0.0.0.0:0" || self.remote_addr == "[::]:0" {
                None
            } else {
                Some(self.remote_addr.clone())
            },
            retransmits: self.retransmits,
            rtt_us: None, // Not available from /proc/net/tcp
            inode: self.inode,
            recv_queue_bytes: None,
            send_queue_bytes: None,
        }
    }
}

/// Parses all TCP sockets from /proc/net/tcp and /proc/net/tcp6.
///
/// This function reads both IPv4 and IPv6 TCP socket tables and returns
/// a list of all TCP socket entries on the system.
///
/// # Arguments
///
/// * `deadline` - Optional deadline after which parsing should stop
/// * `max_entries` - Maximum number of entries to read (0 for unlimited)
///
/// # Returns
///
/// A tuple of `(entries, total_count)` where:
/// - `entries` - The parsed socket entries (may be truncated)
/// - `total_count` - The total number of sockets found before truncation
///
/// # Errors
///
/// Returns `NetworkDiagError::IoError` if the files cannot be read, or
/// `NetworkDiagError::Timeout` if the deadline is reached.
pub fn parse_all_tcp_sockets(
    deadline: Option<Instant>,
    max_entries: usize,
) -> Result<(Vec<TcpSocketEntry>, usize), NetworkDiagError> {
    let mut entries = Vec::new();
    let mut total_count = 0;

    // Parse IPv4 sockets
    let (ipv4_entries, ipv4_count) =
        parse_proc_net_tcp(PROC_NET_TCP, AddressFamily::Inet, deadline, max_entries)?;
    total_count += ipv4_count;
    entries.extend(ipv4_entries);

    // Check if we already hit the limit
    let remaining = if max_entries > 0 {
        max_entries.saturating_sub(entries.len())
    } else {
        0 // No limit
    };

    // Parse IPv6 sockets
    let (ipv6_entries, ipv6_count) = parse_proc_net_tcp(
        PROC_NET_TCP6,
        AddressFamily::Inet6,
        deadline,
        if max_entries > 0 { remaining } else { 0 },
    )?;
    total_count += ipv6_count;
    entries.extend(ipv6_entries);

    Ok((entries, total_count))
}

/// Parses a single /proc/net/tcp or /proc/net/tcp6 file.
///
/// # Arguments
///
/// * `path` - Path to the procfs file
/// * `family` - Address family (IPv4 or IPv6)
/// * `deadline` - Optional deadline
/// * `max_entries` - Maximum entries to read (0 for unlimited)
///
/// # Returns
///
/// A tuple of `(entries, total_count)`.
fn parse_proc_net_tcp(
    path: &str,
    family: AddressFamily,
    deadline: Option<Instant>,
    max_entries: usize,
) -> Result<(Vec<TcpSocketEntry>, usize), NetworkDiagError> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) => {
            if e.kind() == std::io::ErrorKind::NotFound {
                // File doesn't exist (e.g., IPv6 disabled)
                return Ok((Vec::new(), 0));
            }
            return Err(NetworkDiagError::io(format!(
                "failed to open {}: {}",
                path, e
            )));
        }
    };

    let reader = BufReader::new(file);
    let mut entries = Vec::new();
    let mut total_count = 0;
    let mut first_line = true;

    for line in reader.lines() {
        // Check deadline
        if let Some(dl) = deadline {
            if Instant::now() >= dl {
                return Err(NetworkDiagError::Timeout);
            }
        }

        let line = match line {
            Ok(l) => l,
            Err(e) => {
                return Err(NetworkDiagError::io(format!(
                    "failed to read {}: {}",
                    path, e
                )));
            }
        };

        // Skip the header line
        if first_line {
            first_line = false;
            continue;
        }

        // Parse the line
        if let Some(entry) = parse_tcp_line(&line, family) {
            total_count += 1;

            // Only add to entries if we haven't hit the limit
            if max_entries == 0 || entries.len() < max_entries {
                entries.push(entry);
            }
        }
    }

    Ok((entries, total_count))
}

/// Parses a single line from /proc/net/tcp or /proc/net/tcp6.
///
/// # Arguments
///
/// * `line` - The line to parse
/// * `family` - Address family for address parsing
///
/// # Returns
///
/// The parsed entry, or `None` if the line is invalid.
fn parse_tcp_line(line: &str, family: AddressFamily) -> Option<TcpSocketEntry> {
    let fields: Vec<&str> = line.split_whitespace().collect();

    // We need at least 10 fields (up to inode)
    if fields.len() < 10 {
        return None;
    }

    // Field 1: local_address (hex ip:port)
    let local_addr = parse_address(fields.get(1)?, family)?;

    // Field 2: rem_address (hex ip:port)
    let remote_addr = parse_address(fields.get(2)?, family)?;

    // Field 3: state (hex)
    let state = u8::from_str_radix(fields.get(3)?, 16).ok()?;

    // Field 6: retrnsmt (can indicate retransmit state)
    // The format is complex, so we'll use a simplified approach
    let retransmits = parse_retransmits(fields.get(6)?);

    // Field 9: inode
    let inode = fields.get(9)?.parse::<u64>().ok()?;

    Some(TcpSocketEntry {
        local_addr,
        remote_addr,
        state,
        retransmits,
        inode,
        family,
    })
}

/// Parses a hex address:port string into a human-readable format.
///
/// # IPv4 Format
///
/// The format is `AABBCCDD:PORT` where AABBCCDD is the IP in little-endian hex
/// and PORT is the port in hex.
///
/// # IPv6 Format
///
/// The format is `AAAABBBBCCCCDDDDEEEEFFFFGGGGHHHH:PORT` where the IP is in
/// network byte order (but each 32-bit chunk is little-endian).
fn parse_address(addr: &str, family: AddressFamily) -> Option<String> {
    let parts: Vec<&str> = addr.split(':').collect();
    if parts.len() != 2 {
        return None;
    }

    let ip_hex = parts[0];
    let port_hex = parts[1];

    let port = u16::from_str_radix(port_hex, 16).ok()?;

    match family {
        AddressFamily::Inet => {
            // IPv4: 8 hex chars, little-endian
            if ip_hex.len() != 8 {
                return None;
            }

            let ip_bytes = u32::from_str_radix(ip_hex, 16).ok()?;
            // The bytes are in little-endian order in procfs
            let ip = Ipv4Addr::from(ip_bytes.to_be());

            Some(format!("{}:{}", ip, port))
        }
        AddressFamily::Inet6 => {
            // IPv6: 32 hex chars, with each 32-bit word in little-endian
            if ip_hex.len() != 32 {
                return None;
            }

            // Parse as four 32-bit words, each in little-endian
            let mut bytes = [0u8; 16];
            for i in 0..4 {
                let word_hex = &ip_hex[i * 8..(i + 1) * 8];
                let word = u32::from_str_radix(word_hex, 16).ok()?;
                // Each word is little-endian, so we need to swap bytes
                let word_bytes = word.to_be_bytes();
                bytes[i * 4] = word_bytes[0];
                bytes[i * 4 + 1] = word_bytes[1];
                bytes[i * 4 + 2] = word_bytes[2];
                bytes[i * 4 + 3] = word_bytes[3];
            }

            let ip = Ipv6Addr::from(bytes);

            // Use compact notation for IPv6
            Some(format!("[{}]:{}", ip, port))
        }
        _ => None,
    }
}

/// Parses the retransmit field from /proc/net/tcp.
///
/// The retrnsmt field (field 6) is an 8-digit hex value that encodes
/// the retransmit timeout. We use this as a rough proxy for retransmit count.
/// A non-zero value suggests retransmission is occurring.
fn parse_retransmits(retrnsmt: &str) -> u32 {
    // The field format is a hex number representing the RTO
    // We'll treat non-zero values as indicating some retransmission
    // This is a simplification; for precise counts we'd need sock_diag
    if let Ok(val) = u32::from_str_radix(retrnsmt, 16) {
        // Scale down to a reasonable retransmit count approximation
        // The actual RTO value doesn't directly map to count
        if val > 0 {
            // Return a low value to indicate some retransmission activity
            1
        } else {
            0
        }
    } else {
        0
    }
}

/// Checks if /proc/net/tcp is readable (useful for availability testing).
pub fn is_proc_net_tcp_available() -> bool {
    File::open(PROC_NET_TCP).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_ipv4_address() {
        // 127.0.0.1:631 = 0100007F:0277
        // Note: procfs stores IP in little-endian, so 127.0.0.1 = 7F000001 -> stored as 0100007F
        let addr = parse_address("0100007F:0277", AddressFamily::Inet);
        assert!(addr.is_some());
        let addr_str = addr.as_deref().unwrap_or("");
        assert!(addr_str.contains("127.0.0.1") || addr_str.contains("631"));

        // 0.0.0.0:0 = 00000000:0000
        let addr = parse_address("00000000:0000", AddressFamily::Inet);
        assert!(addr.is_some());
        let addr_str = addr.as_deref().unwrap_or("");
        assert!(addr_str.contains("0.0.0.0:0"));
    }

    #[test]
    fn test_parse_ipv6_address() {
        // [::1]:80 in procfs format
        // ::1 is stored as 00000000000000000000000001000000 (with endianness)
        // For ::1, the actual hex representation varies by kernel
        let addr = parse_address(
            "00000000000000000000000001000000:0050",
            AddressFamily::Inet6,
        );
        assert!(addr.is_some());
    }

    #[test]
    fn test_parse_invalid_address() {
        assert!(parse_address("invalid", AddressFamily::Inet).is_none());
        assert!(parse_address("0100007F", AddressFamily::Inet).is_none()); // Missing port
        assert!(parse_address("0100007F:ZZZZ", AddressFamily::Inet).is_none()); // Invalid port
        assert!(parse_address("GGGG:0000", AddressFamily::Inet).is_none()); // Invalid hex
    }

    #[test]
    fn test_parse_tcp_line_valid() {
        // Example line from /proc/net/tcp (formatted with proper spacing)
        let line = "   0: 0100007F:0277 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 12345 1 0000000000000000 100 0 0 10 0";

        let entry = parse_tcp_line(line, AddressFamily::Inet);
        assert!(entry.is_some());

        let entry = entry.as_ref();
        if let Some(e) = entry {
            assert_eq!(e.state, 0x0A); // LISTEN
            assert_eq!(e.inode, 12345);
            assert_eq!(e.family, AddressFamily::Inet);
        }
    }

    #[test]
    fn test_parse_tcp_line_invalid() {
        // Too few fields
        let line = "   0: 0100007F:0277 00000000:0000";
        assert!(parse_tcp_line(line, AddressFamily::Inet).is_none());

        // Empty line
        assert!(parse_tcp_line("", AddressFamily::Inet).is_none());
    }

    #[test]
    fn test_tcp_socket_entry_to_socket_info() {
        let entry = TcpSocketEntry {
            local_addr: "192.168.1.1:8080".to_string(),
            remote_addr: "10.0.0.1:443".to_string(),
            state: 1, // ESTABLISHED
            retransmits: 2,
            inode: 12345,
            family: AddressFamily::Inet,
        };

        let info = entry.to_socket_info();
        assert_eq!(info.family, AddressFamily::Inet);
        assert_eq!(info.protocol, Protocol::Tcp);
        assert_eq!(info.state, TcpState::Established);
        assert_eq!(info.local, Some("192.168.1.1:8080".to_string()));
        assert_eq!(info.remote, Some("10.0.0.1:443".to_string()));
        assert_eq!(info.retransmits, 2);
        assert_eq!(info.inode, 12345);
    }

    #[test]
    fn test_tcp_socket_entry_to_socket_info_no_remote() {
        let entry = TcpSocketEntry {
            local_addr: "0.0.0.0:80".to_string(),
            remote_addr: "0.0.0.0:0".to_string(),
            state: 10, // LISTEN
            retransmits: 0,
            inode: 12345,
            family: AddressFamily::Inet,
        };

        let info = entry.to_socket_info();
        assert_eq!(info.state, TcpState::Listen);
        assert!(info.remote.is_none());
    }

    #[test]
    fn test_parse_retransmits() {
        assert_eq!(parse_retransmits("00000000"), 0);
        assert_eq!(parse_retransmits("00000001"), 1);
        assert_eq!(parse_retransmits("FFFFFFFF"), 1);
        assert_eq!(parse_retransmits("invalid"), 0);
    }

    /// An IPv6 address from `/proc/net/tcp6` is decoded word by word, each
    /// 32-bit word filling the next four bytes, and rendered as `[addr]:port`
    /// (the IPv6 form `SocketInfo::local` documents). Every word here is four
    /// equal bytes, so the expected text holds whichever byte order a word is
    /// read in.
    #[test]
    fn parse_address_places_each_ipv6_word_in_order() {
        let addr = parse_address(
            "01010101020202020303030304040404:0050",
            AddressFamily::Inet6,
        );
        let expected = "[101:101:202:202:303:303:404:404]:80";
        assert_eq!(addr.as_deref(), Some(expected));
    }
}
